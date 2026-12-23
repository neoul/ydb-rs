package ydbx_test

import (
	"context"
	"strings"
	"testing"

	ydbx "github.com/neoul/ydb-rs/ydbx/go"
)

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
	_, err = p.Register("main", "/x/**", ydbx.Registration{Subscriber: true, Local: true})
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

	h.start(t)
	next(t, p, ydbx.Connected)
	if !p.Connected() || p.ID() == "" {
		t.Fatal("not connected again")
	}
	c, err = p.Get("main", "/x/if[name=e0]/mtu")
	ok(t, err)
	if !strings.Contains(c.YAML, "9000") {
		t.Fatalf("%+v", c)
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
	register(t, second, "/x", ydbx.Registration{Owner: true, Priority: 5, NoPreempt: true,
		Group: "x"})
	told := next(t, second, ydbx.Owner)
	if told.State != ydbx.OwnerWaiting || told.Datastore != "main" || told.Path != "/x" {
		t.Fatalf("%+v", told)
	}
	refused(t, second.Merge("main", "/x/v", "1"), ydbx.ErrRemote, "not_owner")
	first.Close()
	if next(t, second, ydbx.Owner).State != ydbx.OwnerFirst {
		t.Fatal("not the owner after the first one is gone")
	}
	ok(t, second.Merge("main", "/x/v", "1"))
}
