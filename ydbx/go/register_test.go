package ydbx_test

import (
	"testing"
	"time"

	ydbx "github.com/neoul/ydb-rs/ydbx/go"
)

// An owner that answers calls.
func asOwner() ydbx.Registration {
	return ydbx.Registration{Owner: true, Handles: []ydbx.Handle{ydbx.HandleCall}}
}

// An owner that answers calls and gives fresh data, at most once in every.
func asRefresher(every time.Duration) ydbx.Registration {
	return ydbx.Registration{Owner: true,
		Handles: []ydbx.Handle{ydbx.HandleCall, ydbx.HandleRefresh}, Refresh: every}
}

// register registers and fails the test on an error.
func register(t *testing.T, p *ydbx.Peer, path string, r ydbx.Registration) uint64 {
	t.Helper()
	reg, err := p.Register("main", path, r)
	ok(t, err)
	return reg
}

func TestAnOwnerAndASubscriber(t *testing.T) {
	h := startHub(t)
	p, ui := h.peer(t, "p"), h.peer(t, "ui")
	r := asOwner()
	r.OnLost = ydbx.OnLostRemove
	own := register(t, p, "/x", r)
	if own == 0 {
		t.Fatal("no number")
	}
	watch := register(t, ui, "/x/**", ydbx.Registration{Subscriber: true, NoInitial: true})
	ok(t, p.Merge("main", "/x/y", "1"))
	// only an event of the kind Owner has a state
	if e := next(t, ui, ydbx.Changed); e.Reg != watch || e.Path != "/x/y" || e.State != ydbx.OwnerNone {
		t.Fatalf("%+v", e)
	}
	// the owner did not give its data, so its path is closed for the other peers
	refused(t, ui.Merge("main", "/x/y", "2"), ydbx.ErrRemote, "owner_lost")
	ok(t, p.Unregister(own))
	refused(t, p.Unregister(own), ydbx.ErrRemote, "bad_value")
	refused(t, p.SendEvent("main", "/x", "alarm"), ydbx.ErrRemote, "not_owner")
	ok(t, ui.Unregister(watch))
	refused(t, ui.Unregister(watch), ydbx.ErrRemote, "bad_value")
}

func TestACallGoesOnlyToAnOwnerThatHandlesCalls(t *testing.T) {
	h := startHub(t)
	p, ui := h.peer(t, "p"), h.peer(t, "ui")
	register(t, p, "/quiet", ydbx.Registration{Owner: true})
	_, err := ui.Call("main", "/quiet/reset", "", time.Second)
	refused(t, err, ydbx.ErrRemote, "no_owner")
	own := register(t, p, "/x", asOwner())
	_, reply, err := ui.Start(ydbx.Request{Kind: ydbx.ReqCall, Datastore: "main", Path: "/x/reset"})
	ok(t, err)
	call := next(t, p, ydbx.Called)
	// the call names the registration of the owner
	if call.Path != "/x/reset" || call.Reg != own {
		t.Fatalf("%+v", call)
	}
	ok(t, p.Respond(call, "done: 1"))
	if r := <-reply; r.Err != nil {
		t.Fatal(r.Err)
	}
}

func TestTheTwoRolesInOneRequest(t *testing.T) {
	h := startHub(t)
	p := h.peer(t, "p")
	reg, reply, err := p.Start(ydbx.Request{Kind: ydbx.ReqRegister, Datastore: "main",
		Path: "/both", Registration: ydbx.Registration{Subscriber: true, Owner: true}})
	ok(t, err)
	if r := <-reply; r.Err != nil {
		t.Fatal(r.Err)
	}
	if next(t, p, ydbx.Synced).Reg != reg {
		t.Fatal("another registration")
	}
	ok(t, p.Merge("main", "/both/z", "1"))
	if next(t, p, ydbx.Changed).Reg != reg {
		t.Fatal("another registration")
	}
	_, reply, err = p.Start(ydbx.Request{Kind: ydbx.ReqUnregister, Reg: reg})
	ok(t, err)
	if r := <-reply; r.Err != nil {
		t.Fatal(r.Err)
	}
	refused(t, p.SendEvent("main", "/both", "alarm"), ydbx.ErrRemote, "not_owner")
}

func TestARegistrationThatCannotBe(t *testing.T) {
	h := startHub(t)
	p := h.peer(t, "p")
	for name, r := range map[string]ydbx.Registration{
		"no role":      {},
		"a handle":     {Owner: true, Handles: []ydbx.Handle{99}},
		"on_lost":      {Owner: true, OnLost: ydbx.OnLost(9)},
		"a short time": asRefresher(-time.Second),
	} {
		_, err := p.Register("main", "/a", r)
		refused(t, err, ydbx.ErrInvalid, "")
		_, _, err = p.Start(ydbx.Request{Kind: ydbx.ReqRegister, Datastore: "main",
			Path: "/a", Registration: r})
		if err == nil {
			t.Fatal(name)
		}
		refused(t, err, ydbx.ErrInvalid, "")
	}
	// the hub refuses what a role cannot have
	_, err := p.Register("main", "/a",
		ydbx.Registration{Subscriber: true, Handles: []ydbx.Handle{ydbx.HandleCall}})
	refused(t, err, ydbx.ErrRemote, "bad_value")
	_, err = p.Register("main", "/a",
		ydbx.Registration{Owner: true, Refresh: 5 * time.Millisecond})
	refused(t, err, ydbx.ErrRemote, "bad_value")
	// nothing stays of them
	register(t, p, "/a", asOwner())
}
