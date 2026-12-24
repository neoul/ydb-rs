package ydbx_test

import (
	"errors"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	ydbx "github.com/neoul/ydb-rs/ydbx/go"
)

func ok(t *testing.T, err error) {
	t.Helper()
	if err != nil {
		t.Fatal(err)
	}
}

// refused checks the kind of a failure and, if `code` is not empty, its code.
func refused(t *testing.T, err error, kind error, code string) *ydbx.Error {
	t.Helper()
	var e *ydbx.Error
	if !errors.Is(err, kind) || !errors.As(err, &e) || (code != "" && e.Code != code) {
		t.Fatalf("want %v %q, got %v", kind, code, err)
	}
	return e
}

func TestAFullSendQueue(t *testing.T) {
	h := startHub(t)
	p, err := ydbx.Connect(h.addr, "go-small", &ydbx.Options{SendQueue: 4096})
	ok(t, err)
	defer p.Close()
	register(t, p, "/q", asOwner())
	refused(t, p.Merge("main", "/q/v", strings.Repeat("v", 8192)), ydbx.ErrQueueFull, "")
	ok(t, p.Merge("main", "/q/v", "small"))
	if ydbx.ErrInCallback == nil {
		t.Fatal("no ErrInCallback")
	}
}

func TestConnect(t *testing.T) {
	h := startHub(t)
	p, err := ydbx.Connect(h.addr, "go", &ydbx.Options{Lease: 2 * time.Second})
	ok(t, err)
	defer p.Close()
	if !strings.HasPrefix(p.ID(), "go.") || p.HubID() == "" || p.Lease() != 2*time.Second {
		t.Fatal(p.ID(), p.HubID(), p.Lease())
	}
	_, err = ydbx.Connect("nowhere://x", "go", nil)
	refused(t, err, ydbx.ErrInvalid, "")
	_, err = ydbx.Connect("unix-abstract://ydbx-go-no-hub", "go", nil)
	if err == nil {
		t.Fatal("connected to no hub")
	}
	_, err = ydbx.Connect(h.addr, "a\x00b", nil)
	refused(t, err, ydbx.ErrInvalid, "")
}

func TestClosedPeerRefuses(t *testing.T) {
	p := startHub(t).peer(t, "go")
	p.Close()
	p.Close()
	_, err := p.Get("main", "/")
	refused(t, err, ydbx.ErrInvalid, "")
	refused(t, p.Lock("shared"), ydbx.ErrInvalid, "")
	if _, open := <-p.Events(); open {
		t.Fatal("the channel is open")
	}
}

func TestDatastoresAndPeers(t *testing.T) {
	p := startHub(t).peer(t, "go")
	stores, err := p.Datastores()
	ok(t, err)
	if len(stores) != 4 || stores[0].Name != "main" || stores[0].Schema != "" ||
		stores[3].CommitTo != "running" {
		t.Fatalf("%+v", stores)
	}
	peers, err := p.ListPeers("go")
	ok(t, err)
	if len(peers) != 1 || peers[0].ID != p.ID() ||
		peers[0].Info["pid"] == "" || len(peers[0].Registrations) != 0 {
		t.Fatalf("%+v", peers)
	}
	none, err := p.ListPeers("nobody")
	ok(t, err)
	if len(none) != 0 {
		t.Fatal(none)
	}
	_, err = p.ListPeers("a\x00b")
	refused(t, err, ydbx.ErrInvalid, "")
}

func TestMergeGetAndClaim(t *testing.T) {
	h := startHub(t)
	p := h.peer(t, "go")
	// A path without an owner is open. The path of an owner that did not give its data is
	// closed for the other peers.
	holder := h.peer(t, "holder")
	_, err := holder.Register("main", "/held", ydbx.Registration{Owner: true})
	ok(t, err)
	e := refused(t, p.Merge("main", "/held", "1"), ydbx.ErrRemote, "owner_lost")
	if !strings.Contains(e.Message, "/held") || !strings.Contains(e.Error(), "owner_lost") {
		t.Fatalf("%+v", e)
	}
	// the flag changes nothing at an open path
	ok(t, p.Merge("main", "/open", "1", ydbx.IgnoreNotOwner()))
	refused(t, p.Remove("main", "/held"), ydbx.ErrRemote, "owner_lost")
	_, err = p.Register("main", "/x", ydbx.Registration{Owner: true, OnLost: ydbx.OnLost(9)})
	refused(t, err, ydbx.ErrInvalid, "")
	own := register(t, p, "/x", asOwner())
	peers, err := p.ListPeers("go")
	ok(t, err)
	regs := peers[0].Registrations
	if len(regs) != 1 || regs[0].Reg != own || regs[0].Datastore != "main" ||
		len(regs[0].Paths) != 1 || regs[0].Paths[0] != "/x" || !regs[0].Subscriber ||
		!regs[0].Owner || len(regs[0].Handles) != 1 || regs[0].Handles[0] != ydbx.HandleCall {
		t.Fatalf("%+v", regs)
	}
	ok(t, p.Merge("main", "/x/y", "text with 한글"))
	c, err := p.Get("main", "/x/y")
	ok(t, err)
	if !c.Found || !strings.Contains(c.YAML, "text with 한글") || c.Version == "" || len(c.Stale) != 0 {
		t.Fatalf("%+v", c)
	}
	c, err = p.Get("main", "/x/none")
	ok(t, err)
	if c.Found {
		t.Fatalf("%+v", c)
	}
	_, err = p.Get("nothing", "/x")
	refused(t, err, ydbx.ErrRemote, "bad_value")
	refused(t, p.Merge("main", "/x", "["), ydbx.ErrInvalid, "")
	refused(t, p.Merge("main", "/x", "a\x00b"), ydbx.ErrInvalid, "")
	ok(t, p.Unregister(own))
	refused(t, p.Unregister(own), ydbx.ErrRemote, "bad_value")
}

func TestEditDeleteAndRemove(t *testing.T) {
	p := startHub(t).peer(t, "go")
	register(t, p, "/x", asOwner())
	ok(t, p.Merge("main", "/x/y", "1"))
	c, err := p.Get("main", "/x")
	ok(t, err)
	changes := []ydbx.Change{{Op: ydbx.OpMerge, Path: "/x/a", YAML: "1"},
		{Op: ydbx.OpRemove, Path: "/x/y"}}
	ok(t, p.Edit("main", changes, ydbx.IfVersion(c.Version)))
	e := refused(t, p.Edit("main", changes, ydbx.IfVersion(c.Version)), ydbx.ErrRemote,
		"version_mismatch")
	if e.ErrorTag != "operation-failed" {
		t.Fatalf("%+v", e)
	}
	create := []ydbx.Change{{Op: ydbx.OpCreate, Path: "/x/a", YAML: "1"}}
	refused(t, p.Edit("main", create), ydbx.ErrRemote, "exists")
	// OpNone changes nothing, and the node must exist (RFC 6241 §7.2)
	ok(t, p.Edit("main", []ydbx.Change{{Op: ydbx.OpNone, Path: "/x/a"}}))
	refused(t, p.Edit("main", []ydbx.Change{{Op: ydbx.OpNone, Path: "/x/none"}}), ydbx.ErrRemote,
		"missing")
	refused(t, p.Edit("main", []ydbx.Change{{Op: ydbx.Op(9), Path: "/x"}}), ydbx.ErrInvalid, "")
	ok(t, p.Delete("main", "/x/a"))
	refused(t, p.Delete("main", "/x/a"), ydbx.ErrRemote, "missing")
	ok(t, p.Remove("main", "/x/a"))
}

func TestLockAndCandidate(t *testing.T) {
	h := startHub(t)
	p, q := h.peer(t, "p"), h.peer(t, "q")
	ok(t, p.Lock("shared"))
	refused(t, q.Lock("shared"), ydbx.ErrRemote, "lock_denied")
	ok(t, p.Unlock("shared"))
	refused(t, p.Unlock("shared"), ydbx.ErrRemote, "lock_denied")

	ok(t, p.Merge("candidate", "/sys/host", "a"))
	ok(t, p.Validate("candidate"))
	ok(t, p.Commit("candidate"))
	c, err := p.Get("running", "/sys/host")
	ok(t, err)
	ok(t, p.Merge("candidate", "/sys/host", "b"))
	ok(t, p.Discard("candidate"))
	d, err := p.Get("candidate", "/sys/host")
	ok(t, err)
	if !strings.HasPrefix(c.YAML, "a") || !strings.HasPrefix(d.YAML, "a") {
		t.Fatal(c.YAML, d.YAML)
	}
	for _, f := range []func(string) error{p.Commit, p.Discard, p.Validate} {
		refused(t, f("main"), ydbx.ErrRemote, "bad_value")
	}
}

// Many goroutines can use one peer: it runs their calls one at a time, and each gets the
// detail of its own failure.
func TestGoroutinesShareAPeer(t *testing.T) {
	p := startHub(t).peer(t, "go")
	register(t, p, "/x", asOwner())
	var wg sync.WaitGroup
	var mu sync.Mutex
	var codes []string
	for range 20 {
		wg.Add(2)
		go func() {
			defer wg.Done()
			if err := p.Merge("main", "/x/y", "1"); err != nil {
				t.Error(err)
			}
		}()
		go func() {
			defer wg.Done()
			var e *ydbx.Error
			if errors.As(p.Delete("main", "/x/none"), &e) {
				mu.Lock()
				codes = append(codes, e.Code)
				mu.Unlock()
			}
		}()
	}
	wg.Wait()
	if len(codes) != 20 || slices.ContainsFunc(codes, func(c string) bool { return c != "missing" }) {
		t.Fatal(codes)
	}
}
