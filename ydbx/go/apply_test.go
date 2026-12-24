package ydbx_test

import (
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	ydbx "github.com/neoul/ydb-rs/ydbx/go"
)

// applier is an owner of a path in `running` that answers its checks and applies in a
// goroutine. Its answer to the load keeps the data of the hub. It keeps what it got. One path has the owners of one group only, so each owner
// of a test has a path of its own.
type applier struct {
	peer   *ydbx.Peer
	reg    uint64
	refuse atomic.Bool
	slow   atomic.Int64 // the time before each answer, in ms
	mu     sync.Mutex
	got    []ydbx.Event
	// the trees of each event: nil if the peer has none
	trees []*ydbx.Trees
}

func own(t *testing.T, h *hub, name string, priority int64, handles ...ydbx.Handle) *applier {
	t.Helper()
	return ownAt(t, h, name, []string{"/sys"}, priority, handles...)
}

// ownAt is an owner of paths: the first one is the path of the registration.
func ownAt(t *testing.T, h *hub, name string, paths []string, priority int64,
	handles ...ydbx.Handle) *applier {
	t.Helper()
	return ownWith(t, h, name, ydbx.Registration{
		Owner: true, Handles: handles, Priority: priority, MorePaths: paths[1:]}, paths[0])
}

// ownWith is an owner of path with registration.
func ownWith(t *testing.T, h *hub, name string, registration ydbx.Registration,
	path string) *applier {
	t.Helper()
	a := &applier{peer: h.peer(t, name)}
	reg, err := a.peer.Register("running", path, registration)
	ok(t, err)
	a.reg = reg
	keepLoad(t, a.peer, "running")
	// An owner that goes without this is lost, and its path stays closed. The cleanups run
	// last in, first out, so this runs before the peer closes.
	t.Cleanup(func() { _ = a.peer.Unregister(reg) })
	go func() {
		for e := range a.peer.Events() {
			if e.Kind != ydbx.Checked && e.Kind != ydbx.Applied {
				continue
			}
			time.Sleep(time.Duration(a.slow.Load()) * time.Millisecond)
			var trees *ydbx.Trees
			if found, err := a.peer.Trees(e); err == nil {
				trees = &found
			}
			if a.refuse.Load() {
				_ = a.peer.RespondError(e, "invalid", "no such host")
			} else {
				_ = a.peer.Respond(e, "")
			}
			a.mu.Lock()
			a.got = append(a.got, e)
			a.trees = append(a.trees, trees)
			a.mu.Unlock()
		}
	}()
	return a
}

// count is the number of events of kind that the applier answered.
func (a *applier) count(kind ydbx.Kind) int {
	a.mu.Lock()
	defer a.mu.Unlock()
	n := 0
	for _, e := range a.got {
		if e.Kind == kind {
			n++
		}
	}
	return n
}

func (a *applier) last(t *testing.T) ydbx.Event {
	t.Helper()
	a.mu.Lock()
	defer a.mu.Unlock()
	if len(a.got) == 0 {
		t.Fatal("the owner got nothing")
	}
	return a.got[len(a.got)-1]
}

// lastTrees gives the trees of the last event: the tree before and the tree after, and
// "(none)" for a tree that is not there.
func (a *applier) lastTrees(t *testing.T) (string, string) {
	t.Helper()
	a.mu.Lock()
	defer a.mu.Unlock()
	if len(a.trees) == 0 || a.trees[len(a.trees)-1] == nil {
		t.Fatal("the owner got no trees")
	}
	text := func(yaml string, has bool) string {
		if !has {
			return "(none)"
		}
		return yaml
	}
	trees := a.trees[len(a.trees)-1]
	return text(trees.Old, trees.HasOld), text(trees.New, trees.HasNew)
}

func host(t *testing.T, ui *ydbx.Peer) string {
	t.Helper()
	c, err := ui.Get("running", "/sys/host")
	ok(t, err)
	return strings.TrimSpace(c.YAML)
}

func TestAnApplierGetsTheDifferencesAndTheTwoTreesOfItsPath(t *testing.T) {
	h := startHub(t)
	ui := h.peer(t, "ui")
	a := own(t, h, "a", 0)
	ok(t, ui.Merge("running", "/sys/host", "r1"))
	e := a.last(t)
	if e.Kind != ydbx.Applied || e.Reg != a.reg || e.Datastore != "running" ||
		e.Path != "/sys" || e.Timeout <= 0 || e.From == "" || len(e.Changes) != 1 {
		t.Fatalf("%+v", e)
	}
	// the path had no data before, and the tree starts at the root
	if old, now := a.lastTrees(t); e.Back || old != "(none)" || now != "sys:\n  host: r1\n" {
		t.Fatalf("%q %q", old, now)
	}
	// an event that has its answer has no trees
	_, err := a.peer.Trees(e)
	refused(t, err, ydbx.ErrInvalid, "")
	_, err = a.peer.Trees(ydbx.Event{Kind: ydbx.Called})
	refused(t, err, ydbx.ErrInvalid, "")
	d := e.Changes[0]
	if d.Op != ydbx.DeltaCreated || d.Path != "/s:sys/host" || d.HasOld || !d.HasNew ||
		strings.TrimSpace(d.New) != "r1" {
		t.Fatalf("%+v", d)
	}
	ok(t, ui.Merge("running", "/sys/host", "r2"))
	d = a.last(t).Changes[0]
	if d.Op != ydbx.DeltaModified || strings.TrimSpace(d.Old) != "r1" ||
		strings.TrimSpace(d.New) != "r2" {
		t.Fatalf("%+v", d)
	}
	if old, now := a.lastTrees(t); old != "sys:\n  host: r1\n" || now != "sys:\n  host: r2\n" {
		t.Fatalf("%q %q", old, now)
	}
	ok(t, ui.Remove("running", "/sys/host"))
	d = a.last(t).Changes[0]
	if d.Op != ydbx.DeltaDeleted || !d.HasOld || d.HasNew || strings.TrimSpace(d.Old) != "r2" {
		t.Fatalf("%+v", d)
	}
	// and it has none after
	if old, now := a.lastTrees(t); old != "sys:\n  host: r2\n" || now != "(none)" {
		t.Fatalf("%q %q", old, now)
	}
}

func TestAnOwnerWithoutTheDataOfItsPathGetsNoTrees(t *testing.T) {
	h := startHub(t)
	ui := h.peer(t, "ui")
	a := ownWith(t, h, "a", ydbx.Registration{
		Owner: true, NoLocal: true}, "/sys")
	ok(t, ui.Merge("running", "/sys/host", "r1"))
	if e := a.last(t); len(e.Changes) != 1 || a.trees[0] != nil {
		t.Fatalf("%+v %+v", e, a.trees[0])
	}
}

func TestAnErrorOfAnApplierIsTheErrorOfTheEditAndTheOthersTakeItBack(t *testing.T) {
	h := startHub(t)
	ui := h.peer(t, "ui")
	a := ownAt(t, h, "a", []string{"/sys/host"}, 0)
	b := ownAt(t, h, "b", []string{"/sys/note"}, -1)
	ok(t, ui.Merge("running", "/sys", "{host: r2, note: n2}"))
	b.refuse.Store(true)
	e := refused(t, ui.Merge("running", "/sys", "{host: r3, note: n3}"), ydbx.ErrRemote, "invalid")
	if !strings.Contains(e.Message, "no such host") {
		t.Fatalf("%+v", e)
	}
	// a second apply, with the differences and the two trees the other way
	for end := time.Now().Add(5 * time.Second); a.count(ydbx.Applied) < 3; {
		if time.Now().After(end) {
			t.Fatal("no second apply")
		}
		time.Sleep(10 * time.Millisecond)
	}
	back := a.last(t)
	if old, now := a.lastTrees(t); !back.Back || old != "sys:\n  host: r3\n" ||
		now != "sys:\n  host: r2\n" {
		t.Fatalf("%+v %q %q", back, old, now)
	}
	d := back.Changes[0]
	if d.Op != ydbx.DeltaModified || strings.TrimSpace(d.Old) != "r3" ||
		strings.TrimSpace(d.New) != "r2" {
		t.Fatalf("%+v", d)
	}
	if b.count(ydbx.Applied) != 2 || host(t, ui) != "r2" {
		t.Fatalf("%d %q", b.count(ydbx.Applied), host(t, ui))
	}
}

func TestAnOwnerWithPathsGetsOnlyTheNodesThatChange(t *testing.T) {
	h := startHub(t)
	ui := h.peer(t, "ui")
	two := ownAt(t, h, "two", []string{"/sys/host", "/sys/note"}, 0)
	ok(t, ui.Merge("running", "/sys", "{host: r1, note: n1}"))
	c := two.last(t).Changes
	if len(c) != 2 || c[0].Path != "/s:sys/host" || c[0].HasOld ||
		strings.TrimSpace(c[0].New) != "r1" || c[1].Path != "/s:sys/note" ||
		strings.TrimSpace(c[1].New) != "n1" {
		t.Fatalf("%+v", c)
	}
	ok(t, ui.Merge("running", "/sys/note", "n2"))
	c = two.last(t).Changes
	if two.count(ydbx.Applied) != 2 || len(c) != 1 || c[0].Path != "/s:sys/note" ||
		strings.TrimSpace(c[0].Old) != "n1" || strings.TrimSpace(c[0].New) != "n2" {
		t.Fatalf("%+v", c)
	}
	// two paths that can match one node
	_, err := ui.Register("running", "/sys/host", ydbx.Registration{
		Owner: true, MorePaths: []string{"/sys"}})
	refused(t, err, ydbx.ErrRemote, "bad_value")
	// a pattern
	ok(t, two.peer.Unregister(two.reg))
	each := ownAt(t, h, "each", []string{"/sys/*"}, 0)
	ok(t, ui.Merge("running", "/sys", "{host: r3, note: n3}"))
	c = each.last(t).Changes
	if len(c) != 2 || c[0].Path != "/s:sys/host" || strings.TrimSpace(c[0].Old) != "r1" ||
		strings.TrimSpace(c[0].New) != "r3" || c[1].Path != "/s:sys/note" ||
		strings.TrimSpace(c[1].New) != "n3" {
		t.Fatalf("%+v", c)
	}
}

func TestAnOwnerThatExaminesEndsTheEditBeforeAnApply(t *testing.T) {
	h := startHub(t)
	ui := h.peer(t, "ui")
	a := ownAt(t, h, "a", []string{"/sys/host"}, 0)
	c := ownAt(t, h, "c", []string{"/sys/note"}, 0, ydbx.HandleCheck)
	c.refuse.Store(true)
	both := "{host: r1, note: n1}"
	refused(t, ui.Merge("running", "/sys", both), ydbx.ErrRemote, "invalid")
	if c.count(ydbx.Checked) != 1 || a.count(ydbx.Applied) != 0 {
		t.Fatalf("%d %d", c.count(ydbx.Checked), a.count(ydbx.Applied))
	}
	c.refuse.Store(false)
	ok(t, ui.Merge("running", "/sys", both))
	// each owner applies, also one that names only the check, and gets the data of its own
	// path
	_, note := c.lastTrees(t)
	_, name := a.lastTrees(t)
	if c.count(ydbx.Checked) != 2 || c.count(ydbx.Applied) != 1 ||
		a.count(ydbx.Applied) != 1 || note != "sys:\n  note: n1\n" ||
		name != "sys:\n  host: r1\n" {
		t.Fatalf("%+v %+v %q %q", c.last(t), a.last(t), note, name)
	}
}

func TestAnEditAndACommitTakeTheTimeThatTheOwnersHave(t *testing.T) {
	h := startHub(t)
	ui := h.peer(t, "ui")
	a := own(t, h, "a", 0)
	change := []ydbx.Change{{Op: ydbx.OpMerge, Path: "/sys/host", YAML: "r1"}}
	a.slow.Store(500)
	refused(t, ui.EditWithin("running", change, 100*time.Millisecond), ydbx.ErrRemote, "timeout")
	time.Sleep(time.Second)
	ok(t, ui.EditWithin("running", change, 5*time.Second))
	if host(t, ui) != "r1" {
		t.Fatal(host(t, ui))
	}
	refused(t, ui.EditWithin("running", change, 60001*time.Millisecond), ydbx.ErrRemote, "bad_value")
	// a time below 1 ms is not the time of the hub
	refused(t, ui.EditWithin("running", change, time.Microsecond), ydbx.ErrInvalid, "")
	ok(t, ui.Merge("candidate", "/sys/host", "r2"))
	refused(t, ui.CommitWithin("candidate", 100*time.Millisecond), ydbx.ErrRemote, "timeout")
	time.Sleep(time.Second)
	ok(t, ui.CommitWithin("candidate", 5*time.Second))
	if host(t, ui) != "r2" {
		t.Fatal(host(t, ui))
	}
	refused(t, ui.CommitWithin("candidate", 0), ydbx.ErrInvalid, "")
	a.slow.Store(0)

	// a request that does not block uses the time of the hub, or its own
	request := ydbx.Request{Kind: ydbx.ReqEdit, Datastore: "running",
		Changes: []ydbx.Change{{Op: ydbx.OpMerge, Path: "/sys/host", YAML: "r3"}}}
	_, reply, err := ui.Start(request)
	ok(t, err)
	ok(t, wait(t, reply).Err)
	request.Timeout = 60001 * time.Millisecond
	_, reply, err = ui.Start(request)
	ok(t, err)
	refused(t, wait(t, reply).Err, ydbx.ErrRemote, "bad_value")
	ok(t, ui.Merge("candidate", "/sys/host", "r4"))
	commit := ydbx.Request{Kind: ydbx.ReqCommit, Datastore: "candidate", Timeout: 61 * time.Second}
	_, reply, err = ui.Start(commit)
	ok(t, err)
	refused(t, wait(t, reply).Err, ydbx.ErrRemote, "bad_value")
	commit.Timeout = 0
	_, reply, err = ui.Start(commit)
	ok(t, err)
	ok(t, wait(t, reply).Err)
}

func TestAnOwnerThatAppliesHasAPathOfTheSchema(t *testing.T) {
	h := startHub(t)
	ui := h.peer(t, "ui")
	r := ydbx.Registration{Owner: true, Handles: []ydbx.Handle{ydbx.HandleCheck}}
	_, err := ui.Register("running", "/nothing", r)
	refused(t, err, ydbx.ErrRemote, "bad_value")
	_, err = ui.Register("running", "/sys", r)
	ok(t, err)
	// only a call, a refresh, a check, an apply and a load have an answer
	refused(t, ui.Respond(ydbx.Event{Kind: ydbx.Changed}, ""), ydbx.ErrInvalid, "")
	refused(t, ui.RespondError(ydbx.Event{Kind: ydbx.Synced}, "invalid", "no"), ydbx.ErrInvalid, "")
}
