// Package ydbx is a peer of the ydb hub, with cgo on libydbx (docs/ffi-design.md).
//
// Build with CGO_LDFLAGS="-L<directory of libydbx>". Data is YAML text. A failure is an
// *Error. errors.Is tells its kind, for example errors.Is(err, ydbx.ErrRemote).
//
// Goroutines can share a Peer. One goroutine owns the connection and sends the requests
// one at a time. A Call does not make the others wait for its reply. Start sends a
// request and returns a channel for the reply. What arrives without a request is on
// Events.
package ydbx

/*
#cgo CFLAGS: -I${SRCDIR}/../include
#cgo LDFLAGS: -lydbx
#include <errno.h>
#include <poll.h>
#include <stdlib.h>
#include <unistd.h>
#include "ydbx.h"

// Wait until the fd of the peer or the wake pipe is readable. An fd of -1 is not watched.
static void ydbx_go_wait(int fd, int wake) {
    struct pollfd fds[2] = {{fd, POLLIN, 0}, {wake, POLLIN, 0}};
    char buffer[64];
    while (poll(fds, 2, -1) < 0 && errno == EINTR) {
    }
    if (fds[1].revents)
        while (read(wake, buffer, sizeof buffer) > 0) {
        }
}
*/
import "C"

import (
	"context"
	"errors"
	"runtime"
	"strconv"
	"strings"
	"sync"
	"syscall"
	"time"
	"unsafe"
)

// The kinds of a failure.
var (
	ErrRemote       = errors.New("ydbx: the hub or a peer refused")
	ErrTimeout      = errors.New("ydbx: no answer in time")
	ErrNotConnected = errors.New("ydbx: not connected")
	ErrInvalid      = errors.New("ydbx: an argument is not usable")
	ErrFailed       = errors.New("ydbx: failed")
	ErrPanic        = errors.New("ydbx: an error in the library")
	// ErrInCallback: a callback of ydbx_serve cannot call the function. The package does
	// not use callbacks, so it gets this only from the C library.
	ErrInCallback = errors.New("ydbx: not permitted in a callback")
	// ErrQueueFull: the send queue of the peer is full. The connection is there: try
	// again later.
	ErrQueueFull = errors.New("ydbx: the send queue is full")
)

// Error is a failure. Code and the error fields are set for what the hub refused.
type Error struct {
	Kind                                            error
	Message, Code, ErrorTag, ErrorAppTag, ErrorPath string
}

func (e *Error) Error() string {
	if e.Code != "" {
		return e.Message + " (" + e.Code + ")"
	}
	return e.Message
}

// Unwrap gives the kind, for errors.Is.
func (e *Error) Unwrap() error { return e.Kind }

func invalid(message string) error { return &Error{Kind: ErrInvalid, Message: message} }

// abiMatches refuses a library whose ABI version `got` is not `want`, the version of the
// header that this package was built with. With another version, the structures do not
// have the same members.
func abiMatches(got, want uint32) error {
	if got == want {
		return nil
	}
	m := "libydbx has the ABI version " + strconv.FormatUint(uint64(got), 10) +
		", and this package is for " + strconv.FormatUint(uint64(want), 10)
	return &Error{Kind: ErrFailed, Message: m}
}

// Options of Connect. The zero value gives the defaults.
type Options struct {
	Lease          time.Duration // 0: the hub decides
	ConnectTimeout time.Duration // 0: 5 s
	MaxFrame       int           // 0: 16 MiB
	// Reconnect makes the peer connect again after the connection is lost. It registers
	// again, and writes the data of its owners again from its local data.
	// Events gives Lost and Connected, and stays open.
	Reconnect bool
	// SendQueue is the most bytes that wait to go to the hub (0: 128 MiB). A request that
	// does not fit is ErrQueueFull.
	SendQueue int
}

// OnLost tells what the hub does with the data of an owner that is lost. The zero value is
// OnLostStale, as in the other languages.
type OnLost int

const (
	OnLostStale OnLost = iota
	OnLostRemove
	OnLostKeep
)

// name gives the name for the C library. An unknown value has a name that the library
// refuses.
func (o OnLost) name() string {
	switch o {
	case OnLostStale:
		return "stale"
	case OnLostRemove:
		return "remove"
	case OnLostKeep:
		return "keep"
	}
	return "unknown"
}

// Handle is a request that an owner answers.
type Handle uint32

const (
	// HandleCall: an event of the kind Called, for a call at the path or below it.
	HandleCall Handle = C.YDBX_HANDLE_CALL
	// HandleRefresh: an event of the kind Refresh, for fresh data before a get.
	HandleRefresh Handle = C.YDBX_HANDLE_REFRESH
	// HandleCheck and HandleApply: the owner gets a change of another peer at its path
	// before the datastore has it (docs/transaction-design.md). In a datastore without a
	// schema, the other peers write at the path of an owner only if it has one of the two
	// (docs/write-rule-design.md).
	// HandleCheck: an event of the kind Checked. The owner says if the change is good.
	HandleCheck Handle = C.YDBX_HANDLE_CHECK
	// HandleApply: an event of the kind Applied. The owner applies the change, or takes it
	// back.
	HandleApply Handle = C.YDBX_HANDLE_APPLY
	// HandleLoad: an event of the kind Load. The owner gives all the data of its paths,
	// when it registers and when it becomes the active peer of its group
	// (docs/owner-load-design.md).
	HandleLoad Handle = C.YDBX_HANDLE_LOAD
)

// OwnerState is the state of an owner at its path.
type OwnerState int

const (
	// OwnerNone: the event is not of the kind Owner.
	OwnerNone OwnerState = C.YDBX_OWNER_NONE
	// OwnerWaiting: another owner with a higher priority, or an earlier one, is the first.
	OwnerWaiting OwnerState = C.YDBX_OWNER_WAITING
	// OwnerFirst: the peer owns the data at the path.
	OwnerFirst OwnerState = C.YDBX_OWNER_FIRST
)

// Registration says what a peer does at a path (docs/register-design.md). The zero value
// has no role: set Subscriber, Owner, or the two.
type Registration struct {
	// Subscriber: the peer gets what changes at the path, which can be a pattern.
	Subscriber bool
	// Owner: the peer writes the data at the path and below it.
	Owner bool
	// Handles lists the requests that an owner answers.
	Handles  []Handle
	Priority int64  // the order of apply between the owners of one change: higher is first
	OnLost   OnLost // the zero value is OnLostStale
	// Refresh is for HandleRefresh: a get asks the owner for fresh data at most once in this
	// time (docs/pull-read-design.md). An owner with HandleRefresh must give it. A time
	// below 1 ms is 1 ms.
	Refresh   time.Duration
	NoInitial bool // a subscriber: no data of now, only what changes
	NoLocal   bool // do not keep what the paths match in the peer
	// MorePaths are more paths of the registration. An owner can also have `[key=*]` and `*`
	// in a path. It owns the nodes that its paths match, and for a change it gets only those
	// that change (docs/register-design.md). A subscriber gets the changes of each path.
	MorePaths []string
	// Group: the owners with the same group are copies of one program. One path has the
	// owners of one group only. Empty: the peer is a group of its own.
	Group string
}

// c gives the registration in C memory, because a request points at it. The caller frees
// it. The strings are in `s`.
func (r Registration) c(s *cstrings) (*C.ydbx_registration, error) {
	if r.Refresh < 0 {
		return nil, invalid("Refresh must be 0 or more")
	}
	size := C.size_t(unsafe.Sizeof(C.ydbx_registration{}))
	c := (*C.ydbx_registration)(C.calloc(1, size))
	if r.Subscriber {
		c.roles |= C.YDBX_ROLE_SUBSCRIBER
	}
	if r.Owner {
		c.roles |= C.YDBX_ROLE_OWNER
	}
	for _, h := range r.Handles {
		c.handles |= C.uint32_t(h)
	}
	c.priority = C.int64_t(r.Priority)
	c.on_lost = s.add(r.OnLost.name())
	if r.NoLocal {
		c.flags |= C.YDBX_REG_NO_LOCAL
	}
	if r.NoInitial {
		c.flags |= C.YDBX_REG_NO_INITIAL
	}
	c.refresh_ms = C.uint64_t(refreshMs(r.Refresh))
	if n := len(r.MorePaths); n > 0 {
		// The array is in C memory, and `s` frees it with the strings.
		array := C.calloc(C.size_t(n), C.size_t(unsafe.Sizeof((*C.char)(nil))))
		s.all = append(s.all, (*C.char)(array))
		for i, p := range r.MorePaths {
			unsafe.Slice((**C.char)(array), n)[i] = s.add(p)
		}
		c.more_paths = (**C.char)(array)
		c.more_path_count = C.size_t(n)
	}
	if r.Group != "" {
		c.group = s.add(r.Group)
	}
	return c, nil
}

// Op is the operation of a Change.
type Op int

const (
	OpMerge   Op = C.YDBX_EDIT_MERGE
	OpReplace Op = C.YDBX_EDIT_REPLACE
	OpCreate  Op = C.YDBX_EDIT_CREATE
	OpDelete  Op = C.YDBX_EDIT_DELETE
	OpRemove  Op = C.YDBX_EDIT_REMOVE
	// OpNone changes nothing, and the node must exist (RFC 6241 §7.2).
	OpNone Op = C.YDBX_EDIT_NONE
)

// Change is one change of an Edit. OpDelete, OpRemove and OpNone need no YAML.
type Change struct {
	Op   Op
	Path string
	YAML string
}

// EditOption changes Merge and Edit.
type EditOption func(*editOptions)

type editOptions struct {
	version string
	flags   C.uint
}

// IfVersion applies the edit only at this version of the datastore.
func IfVersion(version string) EditOption {
	return func(o *editOptions) { o.version = version }
}

// IgnoreNotOwner drops an edit at a path of another owner without an error. It drops also
// a change of the data of another owner below the path.
func IgnoreNotOwner() EditOption {
	return func(o *editOptions) { o.flags |= C.YDBX_IGNORE_NOT_OWNER }
}

// Content is the result of Get.
type Content struct {
	YAML    string
	Found   bool // false: nothing at the path
	Stale   []string
	Version string
	// Unrefreshed names the paths whose owner gave no fresh data for this get
	// (docs/pull-read-design.md).
	Unrefreshed []string
}

// Kind of an Event. It says which fields are set (ydbx_event_kind of ydbx.h).
type Kind int

const (
	Changed   Kind = C.YDBX_EVENT_CHANGE
	Notified  Kind = C.YDBX_EVENT_EVENT
	Stale     Kind = C.YDBX_EVENT_STALE
	Synced    Kind = C.YDBX_EVENT_SYNCED
	Called    Kind = C.YDBX_EVENT_CALL
	Cancelled Kind = C.YDBX_EVENT_CANCELLED
	Failure   Kind = C.YDBX_EVENT_ERROR
	// Lost, Connected and RestoreFailed come only with Options.Reconnect. After Lost,
	// Connected tells that the peer has its state of before the loss again. If a part of
	// the state is not restored, RestoreFailed comes with Failures, and no Connected. The
	// connection works then, and the program decides what to do
	// (docs/reconnect-design.md).
	Lost          Kind = C.YDBX_EVENT_LOST
	Connected     Kind = C.YDBX_EVENT_CONNECTED
	RestoreFailed Kind = C.YDBX_EVENT_RESTORE_FAILED
	// Owner tells the state of an owner registration of the peer: Event.State, Datastore
	// and Path.
	Owner Kind = C.YDBX_EVENT_OWNER
	// Load asks an owner with HandleLoad for all its data at the paths of the registration.
	// Answer with Respond and one tree from the root as YAML, with an empty yaml if the
	// owner has no data, or with RespondError (docs/owner-load-design.md).
	Load Kind = C.YDBX_EVENT_LOAD
	// Loaded is the result of a Load in the hub. Code and Message are empty if the hub has
	// the data, and Warnings is what the check of the whole datastore found. With a Code,
	// the paths stay closed for a change of another peer.
	Loaded Kind = C.YDBX_EVENT_LOADED
	// Refresh asks for fresh data at Path, because a peer reads it. Write the data, then
	// answer with Respond or RespondError. Only an owner with HandleRefresh gets it.
	Refresh Kind = C.YDBX_EVENT_REFRESH
	// Checked asks if a change at the path of the owner is good, before the datastore has
	// it: Changes. Change nothing, and answer with Respond or RespondError. Before the
	// answer, Trees gives the data of the paths before and after the change. Only an owner
	// with HandleCheck gets it (docs/transaction-design.md).
	Checked Kind = C.YDBX_EVENT_CHECK
	// Applied asks the owner to apply a change: Changes and Back. Answer with Respond or
	// RespondError. An error stops the change for all the owners. If the change fails at
	// another owner, a second event has Back and each difference the other way. Only an
	// owner with HandleApply gets it.
	Applied Kind = C.YDBX_EVENT_APPLY
)

// RestorePart is the part of the state of a peer that is not restored.
type RestorePart int

const (
	// RestoreRegistration: the hub refused the registration. The peer does not have it now.
	RestoreRegistration RestorePart = C.YDBX_RESTORE_REGISTRATION
	// RestoreData: the hub refused the data of an owner registration. The registration stays.
	RestoreData RestorePart = C.YDBX_RESTORE_DATA
)

// RestoreFailure is a part of the state of a peer that is not restored after the peer
// connected again.
type RestoreFailure struct {
	Part            RestorePart
	Reg             uint64 // the number of the registration
	Datastore, Path string // of the registration
	Code            string // the error code of the hub, or "timeout"
	Message         string
}

// DeltaOp is what a change does to one entry.
type DeltaOp int

const (
	DeltaCreated  DeltaOp = C.YDBX_DELTA_CREATED
	DeltaModified DeltaOp = C.YDBX_DELTA_MODIFIED
	DeltaDeleted  DeltaOp = C.YDBX_DELTA_DELETED
)

// Delta is one entry of a change that an owner examines or applies: a leaf, an entry of
// a leaf-list or of a list, or a container with presence.
type Delta struct {
	Op   DeltaOp
	Path string // the full path of the entry
	// Old is the value before the change, and New the value after it. HasOld is false
	// for DeltaCreated, and HasNew is false for DeltaDeleted.
	Old, New       string
	HasOld, HasNew bool
}

// Event is what arrived without a call.
type Event struct {
	Kind            Kind
	Reg, ID         uint64 // Reg: the number of the registration
	Timeout         time.Duration
	From, Datastore string
	Path, YAML      string
	HasYAML         bool
	Code, Message   string
	State           OwnerState // of the kind Owner, for Path in Datastore
	// More is of the kind Change: YAML is a part of a change that is too large for one
	// message, and the next part comes after it. The change is complete with the first
	// event that has false here.
	More bool
	// Changes is of the kinds Checked and Applied: the differences of the nodes that the
	// paths of the registration match.
	Changes []Delta
	// Back is of the kind Applied: the event takes back a change that the owner applied.
	Back bool
	// Failures is of the kind RestoreFailed: the parts that are not restored.
	Failures []RestoreFailure
	// Warnings is of the kind Loaded.
	Warnings []string
}

// Trees is the data of the paths of a registration before and after a change that its
// owner examines or applies: the result of Peer.Trees.
type Trees struct {
	// Old is the tree before the change, and New the tree after it, as YAML. Each starts
	// at the root. HasOld and HasNew are false if there is no data.
	Old, New       string
	HasOld, HasNew bool
}

// RequestKind is what a Request of Start does.
type RequestKind int

const (
	ReqRegister   RequestKind = C.YDBX_REQ_REGISTER
	ReqUnregister RequestKind = C.YDBX_REQ_UNREGISTER
	ReqLock       RequestKind = C.YDBX_REQ_LOCK
	ReqUnlock     RequestKind = C.YDBX_REQ_UNLOCK
	ReqCommit     RequestKind = C.YDBX_REQ_COMMIT
	ReqDiscard    RequestKind = C.YDBX_REQ_DISCARD
	ReqValidate   RequestKind = C.YDBX_REQ_VALIDATE
	ReqEdit       RequestKind = C.YDBX_REQ_EDIT
	ReqEvent      RequestKind = C.YDBX_REQ_EVENT
	ReqGet        RequestKind = C.YDBX_REQ_GET
	ReqCall       RequestKind = C.YDBX_REQ_CALL
	ReqListPeers  RequestKind = C.YDBX_REQ_LIST_PEERS
)

// Request is a request of Start. ydbx.h says which fields each kind uses. An empty YAML,
// Name or IfVersion is none.
type Request struct {
	Kind                  RequestKind
	Datastore             string
	Path                  string
	YAML, Name, IfVersion string
	Registration          Registration // ReqRegister
	Changes               []Change
	IgnoreNotOwner        bool
	Reg                   uint64 // ReqUnregister
	// Timeout of ReqCall and ReqGet: 0 is 5 s. Of ReqEdit and ReqCommit, it is the time
	// that the owners have to examine and to apply the change: 0 is the time of the hub.
	Timeout time.Duration
}

// Reply is the reply to a Request. Err is nil when the request did what it says.
type Reply struct {
	Err     error
	Content Content       // of ReqGet
	YAML    string        // of ReqCall
	Peers   []PeerSummary // of ReqListPeers
}

// Datastore is one datastore of the hub. An empty string is a value that is not set.
type Datastore struct {
	Name, Schema, Content, ConfigFrom, MessageDefaults, CommitTo string
}

// RegistrationSummary is one registration of a peer, as ListPeers gives it.
type RegistrationSummary struct {
	Reg               uint64
	Datastore         string
	Paths             []string // one path, or the paths of an owner with more than one
	Subscriber, Owner bool
	Handles           []Handle // the requests that the owner answers
	Priority          int64    // of the owner. 0 without the role owner
}

// PeerSummary is one peer of the hub.
type PeerSummary struct {
	ID, Name      string
	Transport     string
	Info          map[string]string
	Registrations []RegistrationSummary // what the peer does
}

// Peer is a connection to the hub. Close it after use.
type Peer struct {
	mu        sync.Mutex
	id, hubID string
	lease     time.Duration
	offline   bool
	requests  []*request
	closed    bool
	err       error
	inbox     []Event
	lost      bool
	wake      [2]int

	// only the goroutine that owns the peer uses it
	pending map[uint64]chan Reply

	arrived chan struct{}
	events  chan Event
	quit    chan struct{}
	stopped chan struct{}
	once    sync.Once
}

type request struct {
	run  func(*C.ydbx_peer)
	done chan struct{}
	// under Peer.mu: a request is started or cancelled, never both
	started, cancelled bool
}

// Connect makes a peer of the hub at addr. A nil opts is the default.
func Connect(addr, name string, opts *Options) (*Peer, error) {
	if opts == nil {
		opts = &Options{}
	}
	if err := abiMatches(uint32(C.ydbx_abi_version()), C.YDBX_ABI_VERSION); err != nil {
		return nil, err
	}
	p := &Peer{
		pending: map[uint64]chan Reply{},
		arrived: make(chan struct{}, 1),
		events:  make(chan Event),
		quit:    make(chan struct{}),
		stopped: make(chan struct{}),
	}
	if err := syscall.Pipe2(p.wake[:], syscall.O_NONBLOCK|syscall.O_CLOEXEC); err != nil {
		return nil, &Error{Kind: ErrFailed, Message: err.Error()}
	}
	connected := make(chan error)
	go p.own(addr, name, *opts, connected)
	if err := <-connected; err != nil {
		syscall.Close(p.wake[0])
		syscall.Close(p.wake[1])
		return nil, err
	}
	go p.forward()
	return p, nil
}

func connect(addr, name string, opts Options) (*C.ydbx_peer, error) {
	var s cstrings
	defer s.free()
	var o C.ydbx_options
	C.ydbx_options_init(&o, s.add(name))
	o.lease_ms = C.uint64_t(opts.Lease.Milliseconds())
	o.connect_timeout_ms = C.uint32_t(opts.ConnectTimeout.Milliseconds())
	o.max_frame = C.size_t(opts.MaxFrame)
	o.reconnect = cbool(opts.Reconnect)
	if opts.SendQueue < 0 {
		return nil, invalid("SendQueue must be 0 or more")
	}
	o.send_queue = C.size_t(opts.SendQueue)
	address := s.add(addr)
	if s.bad {
		return nil, s.err()
	}
	var peer *C.ydbx_peer
	err := failure(C.ydbx_connect(address, &o, &peer))
	return peer, err
}

// own runs every call of libydbx for this peer. It stays on one OS thread, because
// ydbx_last_error() is of the thread.
func (p *Peer) own(addr, name string, opts Options, connected chan<- error) {
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	peer, err := connect(addr, name, opts)
	if err != nil {
		connected <- err
		return
	}
	p.id = C.GoString(C.ydbx_id(peer))
	p.hubID = C.GoString(C.ydbx_hub_id(peer))
	p.lease = time.Duration(C.ydbx_lease_ms(peer)) * time.Millisecond
	fd := C.ydbx_fd(peer)
	connected <- nil
	defer close(p.stopped)
	for {
		p.mu.Lock()
		requests, closed := p.requests, p.closed
		p.requests = nil
		p.mu.Unlock()
		for _, r := range requests {
			p.mu.Lock()
			r.started = !r.cancelled
			p.mu.Unlock()
			if r.started {
				r.run(peer)
			}
			close(r.done)
		}
		if closed {
			C.ydbx_close(peer)
			p.failPending("the peer is closed")
			return
		}
		// this also sends the heartbeat that keeps the lease
		if fd >= 0 && !p.receive(peer) {
			fd = -1
			p.failPending("the connection is lost")
		}
		C.ydbx_go_wait(fd, C.int(p.wake[0]))
	}
}

// deltasOf gives the entries of a check or of an apply.
func deltasOf(e C.ydbx_event) []Delta {
	if e.delta_count == 0 {
		return nil
	}
	list := make([]Delta, 0, int(e.delta_count))
	for _, d := range unsafe.Slice(e.deltas, e.delta_count) {
		list = append(list, Delta{
			Op: DeltaOp(d.op), Path: C.GoString(d.path),
			Old: C.GoString(d.old_yaml), New: C.GoString(d.new_yaml),
			HasOld: d.old_yaml != nil, HasNew: d.new_yaml != nil,
		})
	}
	return list
}

// failuresOf gives the parts that a restore did not restore.
func failuresOf(e C.ydbx_event) []RestoreFailure {
	if e.failure_count == 0 {
		return nil
	}
	list := make([]RestoreFailure, 0, int(e.failure_count))
	for _, f := range unsafe.Slice(e.failures, e.failure_count) {
		list = append(list, RestoreFailure{
			Part: RestorePart(f.part), Reg: uint64(f.reg),
			Datastore: C.GoString(f.datastore), Path: C.GoString(f.path),
			Code: C.GoString(f.code), Message: C.GoString(f.message),
		})
	}
	return list
}

// warningsOf gives the warnings of a load.
func warningsOf(e C.ydbx_event) []string {
	if e.warning_count == 0 {
		return nil
	}
	list := make([]string, 0, int(e.warning_count))
	for _, w := range unsafe.Slice(e.warnings, e.warning_count) {
		list = append(list, C.GoString(w))
	}
	return list
}

// receive moves what arrived to the inbox. False: the connection is lost.
func (p *Peer) receive(peer *C.ydbx_peer) bool {
	var out *C.ydbx_events
	err := failure(C.ydbx_poll(peer, 0, &out))
	var events []Event
	if err == nil {
		for _, e := range unsafe.Slice(out.items, out.count) {
			if e.kind == C.YDBX_EVENT_REPLY {
				p.deliver(uint64(e.id), replyOf(e.reply))
				continue
			}
			events = append(events, Event{
				Kind: Kind(e.kind), Reg: uint64(e.reg), ID: uint64(e.id),
				Timeout: time.Duration(e.timeout_ms) * time.Millisecond,
				From:    C.GoString(e.from), Datastore: C.GoString(e.datastore),
				Path: C.GoString(e.path), YAML: C.GoString(e.yaml), HasYAML: e.yaml != nil,
				Code: C.GoString(e.code), Message: C.GoString(e.message),
				State:   OwnerState(e.state),
				More:    e.more != 0,
				Changes: deltasOf(e), Back: e.back != 0,
				Failures: failuresOf(e),
				Warnings: warningsOf(e),
			})
		}
		C.ydbx_events_free(out)
	}
	p.mu.Lock()
	p.inbox = append(p.inbox, events...)
	if err != nil {
		p.err, p.lost, p.offline = err, true, true
	}
	for _, e := range events {
		switch e.Kind {
		case Lost:
			p.offline = true
		// the connection works after a restore with a failure too
		case Connected, RestoreFailed:
			p.offline = false
			p.id = C.GoString(C.ydbx_id(peer))
			p.hubID = C.GoString(C.ydbx_hub_id(peer))
			p.lease = time.Duration(C.ydbx_lease_ms(peer)) * time.Millisecond
		}
	}
	p.mu.Unlock()
	if err != nil || len(events) > 0 {
		select {
		case p.arrived <- struct{}{}:
		default:
		}
	}
	return err == nil
}

// deliver gives a reply to its channel. The channel has room for it.
func (p *Peer) deliver(id uint64, r Reply) {
	if c, waits := p.pending[id]; waits {
		delete(p.pending, id)
		c <- r
		close(c)
	}
}

func (p *Peer) failPending(why string) {
	for id := range p.pending {
		p.deliver(id, Reply{Err: &Error{Kind: ErrNotConnected, Message: why}})
	}
}

func replyOf(r *C.struct_ydbx_reply) Reply {
	var out Reply
	if r.status != C.YDBX_OK {
		out.Err = errorOf(r.status, r.error)
	}
	if r.content != nil {
		out.Content = contentOf(r.content)
	}
	out.YAML = C.GoString(r.yaml)
	if r.peers != nil {
		out.Peers = peersOf(r.peers)
	}
	return out
}

func contentOf(c *C.ydbx_content) Content {
	return Content{
		YAML: C.GoString(c.yaml), Found: c.yaml != nil,
		Stale: texts(c.stale, c.stale_count), Version: C.GoString(c.version),
		Unrefreshed: texts(c.unrefreshed, c.unrefreshed_count),
	}
}

func peersOf(found *C.ydbx_peers) []PeerSummary {
	var list []PeerSummary
	for _, q := range unsafe.Slice(found.items, found.count) {
		summary := PeerSummary{
			ID: C.GoString(q.id), Name: C.GoString(q.name),
			Transport: C.GoString(q.transport),
			Info:      map[string]string{},
		}
		for _, pair := range unsafe.Slice(q.info, q.info_count) {
			summary.Info[C.GoString(pair.name)] = C.GoString(pair.value)
		}
		for _, r := range unsafe.Slice(q.registrations, q.registration_count) {
			one := RegistrationSummary{
				Reg: uint64(r.reg), Datastore: C.GoString(r.datastore),
				Paths:      texts(r.paths, r.path_count),
				Subscriber: r.roles&C.YDBX_ROLE_SUBSCRIBER != 0,
				Owner:      r.roles&C.YDBX_ROLE_OWNER != 0,
				Priority:   int64(r.priority),
			}
			for _, h := range []Handle{HandleCall, HandleRefresh, HandleCheck, HandleApply, HandleLoad} {
				if Handle(r.handles)&h != 0 {
					one.Handles = append(one.Handles, h)
				}
			}
			summary.Registrations = append(summary.Registrations, one)
		}
		list = append(list, summary)
	}
	return list
}

// Start sends a request and does not wait for the reply. The channel gets one Reply and
// is then closed. The id of a ReqRegister is the number of the registration.
func (p *Peer) Start(r Request) (uint64, <-chan Reply, error) {
	if r.Timeout == 0 && r.Kind != ReqEdit && r.Kind != ReqCommit {
		r.Timeout = callTimeout
	}
	return p.start(context.Background(), r, nil)
}

// start is Start. With a timeout function, the timeout is asked when the turn comes.
func (p *Peer) start(ctx context.Context, r Request,
	timeout func() time.Duration) (uint64, <-chan Reply, error) {
	var s cstrings
	defer s.free()
	var registration *C.ydbx_registration
	if r.Kind == ReqRegister {
		var err error
		if registration, err = r.Registration.c(&s); err != nil {
			return 0, nil, err
		}
		defer C.free(unsafe.Pointer(registration))
	}
	// in C memory, because the request points at them
	size := C.size_t(unsafe.Sizeof(C.ydbx_change{}))
	changes := (*C.ydbx_change)(C.calloc(C.size_t(len(r.Changes)+1), size))
	defer C.free(unsafe.Pointer(changes))
	for i, c := range r.Changes {
		to := &unsafe.Slice(changes, len(r.Changes))[i]
		to.op, to.path = C.int(c.Op), s.add(c.Path)
		if c.YAML != "" || (c.Op != OpDelete && c.Op != OpRemove && c.Op != OpNone) {
			to.yaml = s.add(c.YAML)
		}
	}
	var request C.ydbx_request
	C.ydbx_request_init(&request, C.int(r.Kind))
	request.datastore = s.add(r.Datastore)
	request.path = s.add(r.Path)
	request.yaml = s.optional(r.YAML)
	request.name = s.optional(r.Name)
	request.if_version = s.optional(r.IfVersion)
	request.registration = registration
	request.changes = changes
	request.change_count = C.size_t(len(r.Changes))
	if r.IgnoreNotOwner {
		request.flags = C.YDBX_IGNORE_NOT_OWNER
	}
	request.reg = C.uint64_t(r.Reg)
	request.timeout_ms = C.uint64_t(r.Timeout.Milliseconds())
	if s.bad {
		return 0, nil, s.err()
	}
	var id C.uint64_t
	reply := make(chan Reply, 1)
	err := p.doContext(ctx, func(peer *C.ydbx_peer) error {
		if timeout != nil {
			request.timeout_ms = C.uint64_t(timeout().Milliseconds())
		}
		err := failure(C.ydbx_start(peer, &request, &id))
		if err == nil {
			p.pending[uint64(id)] = reply
		}
		return err
	})
	if err != nil {
		return 0, nil, err
	}
	return uint64(id), reply, nil
}

// Cancel drops a call that waits for its reply, and tells the hub. Its channel is closed
// without a Reply. Only a call can be cancelled. An id that does not wait does nothing.
func (p *Peer) Cancel(id uint64) error {
	return p.do(func(peer *C.ydbx_peer) error {
		err := failure(C.ydbx_cancel(peer, C.uint64_t(id)))
		if c, waits := p.pending[id]; waits && err == nil {
			delete(p.pending, id)
			close(c)
		}
		return err
	})
}

// forward sends the inbox to Events. A slow reader does not stop the calls.
func (p *Peer) forward() {
	defer close(p.events)
	for {
		p.mu.Lock()
		events, lost := p.inbox, p.lost
		p.inbox = nil
		p.mu.Unlock()
		for _, e := range events {
			select {
			case p.events <- e:
			case <-p.quit:
				return
			}
		}
		if lost {
			return
		}
		select {
		case <-p.arrived:
		case <-p.quit:
			return
		}
	}
}

// do runs f on the goroutine that owns the peer.
func (p *Peer) do(f func(*C.ydbx_peer) error) error {
	return p.doContext(context.Background(), f)
}

// doContext is do, but a cancel of ctx ends the wait for a turn. f then does not run.
func (p *Peer) doContext(ctx context.Context, f func(*C.ydbx_peer) error) error {
	var err error
	r := &request{run: func(peer *C.ydbx_peer) { err = f(peer) }, done: make(chan struct{})}
	p.mu.Lock()
	if p.closed {
		p.mu.Unlock()
		return invalid("the peer is closed")
	}
	p.requests = append(p.requests, r)
	p.signal()
	p.mu.Unlock()
	select {
	case <-r.done:
	case <-ctx.Done():
		p.mu.Lock()
		r.cancelled = !r.started
		p.mu.Unlock()
		if r.cancelled {
			return ctx.Err()
		}
		<-r.done
	}
	return err
}

// signal wakes the owner. A full pipe has a wake that waits already.
func (p *Peer) signal() { _, _ = syscall.Write(p.wake[1], []byte{0}) }

// Close ends the connection and closes Events. A second call does nothing.
func (p *Peer) Close() {
	p.once.Do(func() {
		p.mu.Lock()
		p.closed = true
		p.signal()
		p.mu.Unlock()
		close(p.quit)
		<-p.stopped
		syscall.Close(p.wake[0])
		syscall.Close(p.wake[1])
	})
}

// Events has what arrived without a call, in order. It is closed after Close, or when the
// connection is lost. Events that are not read stay in memory.
func (p *Peer) Events() <-chan Event { return p.events }

// Err tells why the connection is lost, or nil.
func (p *Peer) Err() error {
	p.mu.Lock()
	defer p.mu.Unlock()
	return p.err
}

// Connected tells if the peer has a connection and its state is there. With
// Options.Reconnect it is false between the events Lost and Connected.
func (p *Peer) Connected() bool {
	p.mu.Lock()
	defer p.mu.Unlock()
	return !p.offline && !p.closed
}

// ID is the id that the hub gave to this peer. It changes when the peer connects again.
func (p *Peer) ID() string {
	p.mu.Lock()
	defer p.mu.Unlock()
	return p.id
}

// HubID is the id of the hub.
func (p *Peer) HubID() string {
	p.mu.Lock()
	defer p.mu.Unlock()
	return p.hubID
}

// Lease is the time after which the hub drops a silent peer.
func (p *Peer) Lease() time.Duration {
	p.mu.Lock()
	defer p.mu.Unlock()
	return p.lease
}

// Register says what the peer does at path. The number that comes back tags the events of
// the registration, and Unregister takes it. With Owner, the peer writes the data at path
// and below it. If another owner is the first, an event of the kind Owner tells it. With
// Subscriber, the peer gets the changes and events that match path, which can be a
// pattern. The data of now comes first, then Synced, unless NoInitial is set. The
// peer also keeps the data, for Read, unless NoLocal or NoInitial is set.
func (p *Peer) Register(datastore, path string, r Registration) (uint64, error) {
	var s cstrings
	defer s.free()
	registration, err := r.c(&s)
	if err != nil {
		return 0, err
	}
	defer C.free(unsafe.Pointer(registration))
	d, at := s.add(datastore), s.add(path)
	if s.bad {
		return 0, s.err()
	}
	var reg C.uint64_t
	err = p.do(func(peer *C.ydbx_peer) error {
		return failure(C.ydbx_register(peer, d, at, registration, &reg))
	})
	return uint64(reg), err
}

// Unregister ends a registration. What happens to the data of an owner is its OnLost.
func (p *Peer) Unregister(reg uint64) error {
	return p.do(func(peer *C.ydbx_peer) error {
		return failure(C.ydbx_unregister(peer, C.uint64_t(reg)))
	})
}

// refreshMs is a Refresh in milliseconds: a time below 1 ms is 1 ms.
func refreshMs(d time.Duration) uint64 {
	if d > 0 && d < time.Millisecond {
		return 1
	}
	return uint64(d.Milliseconds())
}

// Lock locks a datastore for this peer.
func (p *Peer) Lock(datastore string) error {
	return p.on1(datastore, func(peer *C.ydbx_peer, d *C.char) C.ydbx_status {
		return C.ydbx_lock(peer, d)
	})
}

// Unlock ends the lock.
func (p *Peer) Unlock(datastore string) error {
	return p.on1(datastore, func(peer *C.ydbx_peer, d *C.char) C.ydbx_status {
		return C.ydbx_unlock(peer, d)
	})
}

// Commit applies a candidate datastore.
func (p *Peer) Commit(candidate string) error {
	return p.on1(candidate, func(peer *C.ydbx_peer, d *C.char) C.ydbx_status {
		return C.ydbx_commit(peer, d)
	})
}

// limit is the time that the owners have for a change, for the library. The library reads
// 0 as the time of the hub, so a time below 1 ms is refused.
func limit(timeout time.Duration) (C.uint64_t, error) {
	if timeout < time.Millisecond {
		return 0, invalid("the time is 1 ms or more")
	}
	return C.uint64_t(timeout.Milliseconds()), nil
}

// CommitWithin is Commit that gives the owners timeout to examine and to apply the change
// (docs/transaction-design.md). Commit gives them the time of the hub.
func (p *Peer) CommitWithin(candidate string, timeout time.Duration) error {
	ms, err := limit(timeout)
	if err != nil {
		return err
	}
	return p.on1(candidate, func(peer *C.ydbx_peer, d *C.char) C.ydbx_status {
		return C.ydbx_commit_within(peer, d, ms)
	})
}

// Discard drops the changes of a candidate datastore.
func (p *Peer) Discard(candidate string) error {
	return p.on1(candidate, func(peer *C.ydbx_peer, d *C.char) C.ydbx_status {
		return C.ydbx_discard(peer, d)
	})
}

// Validate checks a datastore against its schema.
func (p *Peer) Validate(datastore string) error {
	return p.on1(datastore, func(peer *C.ydbx_peer, d *C.char) C.ydbx_status {
		return C.ydbx_validate(peer, d)
	})
}

// Merge merges yaml at path.
func (p *Peer) Merge(datastore, path, yaml string, opts ...EditOption) error {
	return p.Edit(datastore, []Change{{Op: OpMerge, Path: path, YAML: yaml}}, opts...)
}

// Delete deletes the data at path. It fails if there is none.
func (p *Peer) Delete(datastore, path string) error {
	return p.on2(datastore, path, func(peer *C.ydbx_peer, d, at *C.char) C.ydbx_status {
		return C.ydbx_delete(peer, d, at)
	})
}

// Remove deletes the data at path, if there is some.
func (p *Peer) Remove(datastore, path string) error {
	return p.on2(datastore, path, func(peer *C.ydbx_peer, d, at *C.char) C.ydbx_status {
		return C.ydbx_remove(peer, d, at)
	})
}

// Edit applies all changes, or none.
func (p *Peer) Edit(datastore string, changes []Change, opts ...EditOption) error {
	return p.edit(datastore, changes, 0, opts)
}

// EditWithin is Edit that gives the owners timeout to examine and to apply the change
// (docs/transaction-design.md). Edit gives them the time of the hub.
func (p *Peer) EditWithin(datastore string, changes []Change, timeout time.Duration,
	opts ...EditOption) error {
	ms, err := limit(timeout)
	if err != nil {
		return err
	}
	return p.edit(datastore, changes, ms, opts)
}

// edit is Edit. With ms 0, the owners have the time of the hub.
func (p *Peer) edit(datastore string, changes []Change, ms C.uint64_t,
	opts []EditOption) error {
	var o editOptions
	for _, opt := range opts {
		opt(&o)
	}
	var s cstrings
	defer s.free()
	d := s.add(datastore)
	list := make([]C.ydbx_change, len(changes))
	for i, c := range changes {
		list[i] = C.ydbx_change{op: C.int(c.Op), path: s.add(c.Path)}
		if c.YAML != "" || (c.Op != OpDelete && c.Op != OpRemove && c.Op != OpNone) {
			list[i].yaml = s.add(c.YAML)
		}
	}
	version := s.optional(o.version)
	if s.bad {
		return s.err()
	}
	return p.do(func(peer *C.ydbx_peer) error {
		return failure(C.ydbx_edit_within(peer, d, unsafe.SliceData(list), C.size_t(len(list)),
			version, o.flags, ms))
	})
}

// Get reads the data at path. The hub waits up to 5 s for fresh data from the owners.
func (p *Peer) Get(datastore, path string) (Content, error) {
	return p.GetWithin(datastore, path, callTimeout)
}

// GetWithin is Get that waits up to timeout for fresh data from the owners.
// Content.Unrefreshed names the paths that got none.
func (p *Peer) GetWithin(datastore, path string, timeout time.Duration) (Content, error) {
	var content Content
	err := p.on2(datastore, path, func(peer *C.ydbx_peer, d, at *C.char) C.ydbx_status {
		var out *C.ydbx_content
		status := C.ydbx_get_within(peer, d, at, C.uint64_t(timeout.Milliseconds()), &out)
		if status == C.YDBX_OK {
			content = contentOf(out)
			C.ydbx_content_free(out)
		}
		return status
	})
	return content, err
}

// Datastores lists the datastores of the hub.
func (p *Peer) Datastores() ([]Datastore, error) {
	var list []Datastore
	err := p.do(func(peer *C.ydbx_peer) error {
		var out *C.ydbx_datastores
		if err := failure(C.ydbx_get_datastores(peer, &out)); err != nil {
			return err
		}
		defer C.ydbx_datastores_free(out)
		for _, d := range unsafe.Slice(out.items, out.count) {
			list = append(list, Datastore{
				Name:   C.GoString(d.name),
				Schema: C.GoString(d.schema), Content: C.GoString(d.content),
				ConfigFrom: C.GoString(d.config_from), MessageDefaults: C.GoString(d.message_defaults),
				CommitTo: C.GoString(d.commit_to),
			})
		}
		return nil
	})
	return list, err
}

// ListPeers lists the peers of the hub. An empty name is every peer.
func (p *Peer) ListPeers(name string) ([]PeerSummary, error) {
	var s cstrings
	defer s.free()
	filter := s.optional(name)
	if s.bad {
		return nil, s.err()
	}
	var list []PeerSummary
	err := p.do(func(peer *C.ydbx_peer) error {
		var out *C.ydbx_peers
		if err := failure(C.ydbx_list_peers(peer, filter, &out)); err != nil {
			return err
		}
		defer C.ydbx_peers_free(out)
		list = peersOf(out)
		return nil
	})
	return list, err
}

// SendEvent sends an event of the data at path to its subscribers.
func (p *Peer) SendEvent(datastore, path, yaml string) error {
	var s cstrings
	defer s.free()
	d, at, data := s.add(datastore), s.add(path), s.add(yaml)
	if s.bad {
		return s.err()
	}
	return p.do(func(peer *C.ydbx_peer) error {
		return failure(C.ydbx_event_send(peer, d, at, data))
	})
}

// Read reads the data that the peer keeps at path. No message goes to the hub. The
// error is ErrInvalid if no local registration has the path. The Version is empty.
func (p *Peer) Read(datastore, path string) (Content, error) {
	var content Content
	err := p.on2(datastore, path, func(peer *C.ydbx_peer, d, at *C.char) C.ydbx_status {
		var out *C.ydbx_content
		status := C.ydbx_read(peer, d, at, &out)
		if status == C.YDBX_OK {
			content = contentOf(out)
			C.ydbx_content_free(out)
		}
		return status
	})
	return content, err
}

// Call asks the owner of path and waits for the reply. An empty yaml or reply is none.
func (p *Peer) Call(datastore, path, yaml string, timeout time.Duration) (string, error) {
	return p.call(context.Background(), datastore, path, yaml,
		func() time.Duration { return timeout })
}

// The timeout of CallContext when the context has no deadline.
const callTimeout = 5 * time.Second

// CallContext is Call with a context. The time to the deadline of ctx is the timeout of
// the call, or 5 s without a deadline. When the deadline ends the call, errors.Is finds
// context.DeadlineExceeded.
//
// A cancel of ctx ends the wait. The peer then cancels the call, and the hub tells the
// owner.
func (p *Peer) CallContext(ctx context.Context, datastore, path, yaml string) (string, error) {
	if err := ctx.Err(); err != nil {
		return "", err
	}
	deadline, limited := ctx.Deadline()
	reply, err := p.call(ctx, datastore, path, yaml, func() time.Duration {
		if !limited {
			return callTimeout
		}
		// whole milliseconds, and never zero
		return max(time.Until(deadline).Truncate(time.Millisecond), time.Millisecond)
	})
	var e *Error
	if limited && errors.As(err, &e) && (e.Code == "timeout" || e.Kind == ErrTimeout) &&
		!errors.Is(err, context.DeadlineExceeded) {
		err = errors.Join(err, context.DeadlineExceeded)
	}
	return reply, err
}

// call starts a call and waits for its reply or the end of ctx.
func (p *Peer) call(ctx context.Context, datastore, path, yaml string,
	timeout func() time.Duration) (string, error) {
	r := Request{Kind: ReqCall, Datastore: datastore, Path: path, YAML: yaml}
	id, reply, err := p.start(ctx, r, timeout)
	if err != nil {
		return "", err
	}
	select {
	case got := <-reply:
		return got.YAML, got.Err
	case <-ctx.Done():
	}
	// it fails only when the peer is closed, and the call ends then too
	_ = p.Cancel(id)
	// a reply that came before the cancel counts
	if got, open := <-reply; open {
		return got.YAML, got.Err
	}
	if errors.Is(ctx.Err(), context.DeadlineExceeded) {
		late := &Error{Kind: ErrTimeout, Message: "no answer in time"}
		return "", errors.Join(late, context.DeadlineExceeded)
	}
	return "", ctx.Err()
}

// answerable says if an event has an answer.
func answerable(e Event) error {
	switch e.Kind {
	case Called, Refresh, Checked, Applied, Load:
		return nil
	}
	return invalid("the event is not a call, a refresh, a check, an apply or a load")
}

// Trees gives the data of the paths of the registration before and after the change of a
// Checked or Applied event. Each is one tree from the root with all the nodes of the paths,
// also those that stay. The peer makes them from the data that the registration keeps. The
// error is ErrInvalid if the registration keeps no data (NoLocal), or if the event has its
// answer.
func (p *Peer) Trees(event Event) (Trees, error) {
	var trees Trees
	if event.Kind != Checked && event.Kind != Applied {
		return trees, invalid("the event is not a check or an apply")
	}
	var s cstrings
	defer s.free()
	from := s.add(event.From)
	if s.bad {
		return trees, s.err()
	}
	err := p.do(func(peer *C.ydbx_peer) error {
		var out *C.ydbx_trees
		if err := failure(C.ydbx_change_trees(peer, from, C.uint64_t(event.ID), &out)); err != nil {
			return err
		}
		trees = Trees{
			Old: C.GoString(out.old_yaml), New: C.GoString(out.new_yaml),
			HasOld: out.old_yaml != nil, HasNew: out.new_yaml != nil,
		}
		C.ydbx_trees_free(out)
		return nil
	})
	return trees, err
}

// Respond answers a Called, Refresh, Checked, Applied or Load event. An empty yaml is a
// reply without data.
func (p *Peer) Respond(call Event, yaml string) error {
	if err := answerable(call); err != nil {
		return err
	}
	var s cstrings
	defer s.free()
	from, data := s.add(call.From), s.optional(yaml)
	if s.bad {
		return s.err()
	}
	return p.do(func(peer *C.ydbx_peer) error {
		return failure(C.ydbx_respond(peer, from, C.uint64_t(call.ID), data))
	})
}

// RespondError answers a Called, Refresh, Checked, Applied or Load event with a failure.
func (p *Peer) RespondError(call Event, code, message string) error {
	if err := answerable(call); err != nil {
		return err
	}
	var s cstrings
	defer s.free()
	from, c, m := s.add(call.From), s.add(code), s.add(message)
	if s.bad {
		return s.err()
	}
	return p.do(func(peer *C.ydbx_peer) error {
		return failure(C.ydbx_respond_error(peer, from, C.uint64_t(call.ID), c, m))
	})
}

func (p *Peer) on1(a string, f func(*C.ydbx_peer, *C.char) C.ydbx_status) error {
	var s cstrings
	defer s.free()
	x := s.add(a)
	if s.bad {
		return s.err()
	}
	return p.do(func(peer *C.ydbx_peer) error { return failure(f(peer, x)) })
}

func (p *Peer) on2(a, b string, f func(*C.ydbx_peer, *C.char, *C.char) C.ydbx_status) error {
	var s cstrings
	defer s.free()
	x, y := s.add(a), s.add(b)
	if s.bad {
		return s.err()
	}
	return p.do(func(peer *C.ydbx_peer) error { return failure(f(peer, x, y)) })
}

// failure makes the Error of a status. Call it on the thread of the call.
func failure(status C.ydbx_status) error {
	if status == C.YDBX_OK {
		return nil
	}
	return errorOf(status, C.ydbx_last_error())
}

func errorOf(status C.ydbx_status, e *C.ydbx_error) error {
	kind := ErrFailed
	switch status {
	case C.YDBX_REMOTE:
		kind = ErrRemote
	case C.YDBX_TIMEOUT:
		kind = ErrTimeout
	case C.YDBX_NOT_CONNECTED:
		kind = ErrNotConnected
	case C.YDBX_INVALID:
		kind = ErrInvalid
	case C.YDBX_PANIC:
		kind = ErrPanic
	case C.YDBX_IN_CALLBACK:
		kind = ErrInCallback
	case C.YDBX_QUEUE_FULL:
		kind = ErrQueueFull
	}
	return &Error{
		Kind: kind, Message: C.GoString(e.message), Code: C.GoString(e.code),
		ErrorTag: C.GoString(e.error_tag), ErrorAppTag: C.GoString(e.error_app_tag),
		ErrorPath: C.GoString(e.error_path),
	}
}

// cstrings holds the C copies of the arguments of one call.
type cstrings struct {
	all []*C.char
	bad bool
}

func (s *cstrings) add(text string) *C.char {
	// a zero byte would cut the string
	if strings.IndexByte(text, 0) >= 0 {
		s.bad = true
	}
	c := C.CString(text)
	s.all = append(s.all, c)
	return c
}

// optional is nil for an empty string.
func (s *cstrings) optional(text string) *C.char {
	if text == "" {
		return nil
	}
	return s.add(text)
}

func (s *cstrings) err() error { return invalid("a string for the library cannot hold a zero byte") }

func (s *cstrings) free() {
	for _, c := range s.all {
		C.free(unsafe.Pointer(c))
	}
}

func texts(items **C.char, count C.size_t) []string {
	var list []string
	for _, item := range unsafe.Slice(items, count) {
		list = append(list, C.GoString(item))
	}
	return list
}

func cbool(b bool) C.int {
	if b {
		return 1
	}
	return 0
}
