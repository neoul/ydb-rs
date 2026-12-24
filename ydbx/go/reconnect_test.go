package ydbx_test

import (
	"context"
	"strings"
	"testing"
	"time"

	ydbx "github.com/neoul/ydb-rs/ydbx/go"
)

// restored waits until `p` is connected again and the hub has the result of `loads` loads.
// It answers each Load with the data that the peer held. It gives the event Connected or
// RestoreFailed, and the events Load.
func restored(t *testing.T, p *ydbx.Peer, loads int) (ydbx.Event, []ydbx.Event) {
	t.Helper()
	var result ydbx.Event
	var asked []ydbx.Event
	timeout := time.After(10 * time.Second)
	for done, loaded := false, 0; !done || loaded < loads; {
		select {
		case e, open := <-p.Events():
			if !open {
				t.Fatalf("closed before the restore: %v", p.Err())
			}
			answerLoad(t, p, e)
			switch e.Kind {
			case ydbx.Load:
				asked = append(asked, e)
			case ydbx.Loaded:
				if e.Code != "" {
					t.Fatalf("%+v", e)
				}
				loaded++
			case ydbx.Connected, ydbx.RestoreFailed:
				if done {
					t.Fatalf("a second result of one restore: %+v", e)
				}
				result, done = e, true
			}
		case <-timeout:
			t.Fatalf("no restore: %+v, %d of %d loads", result, loaded, loads)
		}
	}
	return result, asked
}

// A peer that connects again (docs/reconnect-design.md).
func TestAPeerConnectsAgainAndKeepsItsData(t *testing.T) {
	h := startHub(t)
	p, err := ydbx.Connect(h.addr, "p", &ydbx.Options{Reconnect: true})
	ok(t, err)
	t.Cleanup(p.Close)
	if !p.Connected() {
		t.Fatal("not connected")
	}
	register(t, p, "/x", asOwner())
	_, err = p.Register("main", "/x/**", ydbx.Registration{Subscriber: true})
	ok(t, err)
	ok(t, p.Merge("main", "/x/if[name=e0]/mtu", "1500"))

	h.stop()
	next(t, p, ydbx.Lost)
	if p.Connected() {
		t.Fatal("connected without a hub")
	}
	// a write of data that the peer holds goes into the local data
	ok(t, p.Merge("main", "/x/if[name=e0]/mtu", "9000"))
	c, err := p.Read("main", "/x/if[name=e0]/mtu")
	ok(t, err)
	if !strings.Contains(c.YAML, "9000") {
		t.Fatalf("%+v", c)
	}
	_, err = p.Get("main", "/x")
	refused(t, err, ydbx.ErrNotConnected, "")
	refused(t, p.Merge("main", "/y", "1"), ydbx.ErrNotConnected, "")

	// The peer does not write the data again. The hub asks for it, and the Load has the
	// data that the peer held.
	h.start(t)
	result, asked := restored(t, p, 1)
	if result.Kind != ydbx.Connected || !p.Connected() || p.ID() == "" {
		t.Fatal("not connected again")
	}
	if len(asked) != 1 || !asked[0].HasYAML || !strings.Contains(asked[0].YAML, "9000") {
		t.Fatalf("%+v", asked)
	}
	c, err = p.Get("main", "/x/if[name=e0]/mtu")
	ok(t, err)
	if !strings.Contains(c.YAML, "9000") {
		t.Fatalf("%+v", c)
	}
}

func TestARegistrationThatIsNotRestoredGivesRestoreFailed(t *testing.T) {
	h := startHub(t)
	p, err := ydbx.Connect(h.addr, "p", &ydbx.Options{Reconnect: true})
	ok(t, err)
	t.Cleanup(p.Close)
	gone, err := p.Register("shared", "/z", asOwner())
	ok(t, err)
	register(t, p, "/x", asOwner())
	h.stop()
	next(t, p, ydbx.Lost)
	// the new hub has no datastore `shared`
	h.startWith(t, false)
	failed, _ := restored(t, p, 1)
	if failed.Kind != ydbx.RestoreFailed {
		t.Fatal("connected with a registration that is not restored")
	}
	if len(failed.Failures) != 1 {
		t.Fatalf("%+v", failed)
	}
	f := failed.Failures[0]
	if f.Reg != gone || f.Datastore != "shared" || f.Path != "/z" || f.Code != "bad_value" || f.Message == "" {
		t.Fatalf("%+v", f)
	}
	// the connection works, and the other registration is there
	if !p.Connected() || p.ID() == "" {
		t.Fatal("not connected after the restore")
	}
	ok(t, p.Merge("main", "/x/v", "1"))
	refused(t, p.Merge("shared", "/z/v", "1"), ydbx.ErrRemote, "bad_value")
	// a restore without a failure gives Connected
	h.stop()
	next(t, p, ydbx.Lost)
	h.start(t)
	if e, _ := restored(t, p, 1); e.Kind != ydbx.Connected || len(e.Failures) != 0 {
		t.Fatalf("%+v", e)
	}
}

func TestAPeerWithoutTheOptionEndsWithItsConnection(t *testing.T) {
	h := startHub(t)
	p := h.peer(t, "p")
	h.stop()
	for e := range p.Events() {
		if e.Kind == ydbx.Lost {
			t.Fatal("a lost event without the option")
		}
	}
	if p.Connected() || p.Err() == nil {
		t.Fatal("connected without a hub")
	}
	h.start(t)
	_, err := p.Get("main", "/x")
	refused(t, err, ydbx.ErrNotConnected, "")
}

func TestACallWithoutAnAnswerIsCancelledBeforeTheLossIsTold(t *testing.T) {
	h := startHub(t)
	p, err := ydbx.Connect(h.addr, "p", &ydbx.Options{Reconnect: true})
	ok(t, err)
	t.Cleanup(p.Close)
	register(t, p, "/x", asOwner())
	done := start(context.Background(), h.peer(t, "ui"))
	call := next(t, p, ydbx.Called)
	h.stop()
	for {
		e := <-p.Events()
		if e.Kind == ydbx.Lost {
			t.Fatal("the loss is told before the call is cancelled")
		}
		if e.Kind == ydbx.Cancelled {
			if e.ID != call.ID {
				t.Fatal("another call")
			}
			break
		}
	}
	next(t, p, ydbx.Lost)
	refused(t, p.Respond(call, ""), ydbx.ErrNotConnected, "")
	// the peer that called has no option, so its call ends with its connection
	if r := <-done; r.err == nil {
		t.Fatal("the call has a reply")
	}
}

func TestAnOwnerBehindAnotherOneLearnsItsState(t *testing.T) {
	h := startHub(t)
	first, second := h.peer(t, "first"), h.peer(t, "second")
	register(t, first, "/x", ydbx.Registration{Owner: true, Priority: 10, Group: "x"})
	register(t, second, "/x", ydbx.Registration{Owner: true, Priority: 5, Group: "x"})
	told := next(t, second, ydbx.Owner)
	if told.State != ydbx.OwnerWaiting || told.Datastore != "main" || told.Path != "/x" {
		t.Fatalf("%+v", told)
	}
	// a peer of a group that waits gets no load
	quiet(t, second)
	// the active peer did not give its data, so the path is closed for the peer that waits
	refused(t, second.Merge("main", "/x/v", "1"), ydbx.ErrRemote, "owner_lost")
	giveLoad(t, first, "")
	// then a write of the peer that waits goes to the active peer as an apply
	_, reply, err := second.Start(ydbx.Request{Kind: ydbx.ReqEdit, Datastore: "main",
		Changes: []ydbx.Change{{Op: ydbx.OpMerge, Path: "/x/v", YAML: "1"}}})
	ok(t, err)
	ok(t, first.RespondError(next(t, first, ydbx.Applied), "denied", "not from you"))
	refused(t, wait(t, reply).Err, ydbx.ErrRemote, "denied")
	// the peer that waits becomes the active peer: it learns its state and gets the load
	first.Close()
	timeout := time.After(10 * time.Second)
	for isFirst, loaded := false, false; !isFirst || !loaded; {
		select {
		case e := <-second.Events():
			answerLoad(t, second, e)
			switch e.Kind {
			case ydbx.Owner:
				isFirst = e.State == ydbx.OwnerFirst
			case ydbx.Loaded:
				loaded = e.Code == ""
			}
		case <-timeout:
			t.Fatalf("the owner %v, the load %v", isFirst, loaded)
		}
	}
	ok(t, second.Merge("main", "/x/v", "1"))
}
