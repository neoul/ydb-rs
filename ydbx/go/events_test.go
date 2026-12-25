package ydbx_test

import (
	"bufio"
	"context"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"

	ydbx "github.com/neoul/ydb-rs/ydbx/go"
)

func next(t *testing.T, p *ydbx.Peer, kind ydbx.Kind) ydbx.Event {
	t.Helper()
	timeout := time.After(10 * time.Second)
	for {
		select {
		case e, open := <-p.Events():
			if !open {
				t.Fatalf("closed before an event of kind %v: %v", kind, p.Err())
			}
			if e.Kind == kind {
				return e
			}
		case <-timeout:
			t.Fatalf("no event of kind %v", kind)
		}
	}
}

func quiet(t *testing.T, p *ydbx.Peer) {
	t.Helper()
	select {
	case e := <-p.Events():
		t.Fatalf("%+v", e)
	case <-time.After(100 * time.Millisecond):
	}
}

func TestSubscribe(t *testing.T) {
	h := startHub(t)
	p, ui := h.peer(t, "p"), h.peer(t, "ui")
	register(t, p, "/x", asOwner())
	_, err := ui.Register("main", "bad", ydbx.Registration{Subscriber: true, NoLocal: true})
	refused(t, err, ydbx.ErrRemote, "bad_value")
	sub, err := ui.Register("main", "/x/**", ydbx.Registration{Subscriber: true})
	ok(t, err)
	if next(t, ui, ydbx.Synced).Reg != sub {
		t.Fatal("another subscription")
	}
	quiet(t, ui)
	ok(t, p.Merge("main", "/x/y", "1"))
	e := next(t, ui, ydbx.Changed)
	if e.Reg != sub || e.Path != "/x/y" || !e.HasYAML || !strings.HasPrefix(e.YAML, "1") {
		t.Fatalf("%+v", e)
	}
	ok(t, p.Delete("main", "/x/y"))
	if next(t, ui, ydbx.Changed).HasYAML {
		t.Fatal("a delete has data")
	}
	ok(t, p.SendEvent("main", "/x", "alarm"))
	if !strings.Contains(next(t, ui, ydbx.Notified).YAML, "alarm") {
		t.Fatal("no alarm")
	}
	refused(t, ui.SendEvent("main", "/x", "alarm"), ydbx.ErrRemote, "not_owner")
	ok(t, p.Merge("main", "/x/s", "1"))
	p.Close()
	if !strings.Contains(next(t, ui, ydbx.Stale).Path, "/x") {
		t.Fatal("no stale path")
	}
	c, err := ui.Get("main", "/x/s")
	ok(t, err)
	if len(c.Stale) == 0 {
		t.Fatalf("%+v", c)
	}
	ok(t, ui.Unregister(sub))
	refused(t, ui.Unregister(sub), ydbx.ErrRemote, "bad_value")
}

func TestAChangeThatIsLargerThanAMessageComesInParts(t *testing.T) {
	h := startHub(t)
	p := h.peer(t, "p")
	small, err := ydbx.Connect(h.addr, "small", &ydbx.Options{MaxFrame: 1024})
	ok(t, err)
	t.Cleanup(small.Close)
	register(t, p, "/x", asOwner())
	sub, err := small.Register("main", "/x/**", ydbx.Registration{Subscriber: true})
	ok(t, err)
	next(t, small, ydbx.Synced)
	var members []string
	for i := 0; i < 40; i++ {
		members = append(members, fmt.Sprintf("k%d: v%040d", i, i))
	}
	ok(t, p.Merge("main", "/x/big", "{"+strings.Join(members, ", ")+"}"))
	parts, values := 0, 0
	for more := true; more; parts++ {
		e := next(t, small, ydbx.Changed)
		if e.Reg != sub {
			t.Fatalf("%+v", e)
		}
		values += strings.Count(e.YAML, ": v")
		more = e.More
	}
	if parts < 2 || values != 40 {
		t.Fatalf("%d parts with %d values", parts, values)
	}
	// a small change is whole
	ok(t, p.Merge("main", "/x/big/k0", "1"))
	if next(t, small, ydbx.Changed).More {
		t.Fatal("a small change tells that more comes")
	}
}

// A reader of the events can call the peer: events that wait do not stop a call.
func TestACallWhileEventsWait(t *testing.T) {
	p := startHub(t).peer(t, "p")
	register(t, p, "/x", asOwner())
	_, err := p.Register("main", "/x/**", ydbx.Registration{Subscriber: true, NoInitial: true})
	ok(t, err)
	for range 100 {
		ok(t, p.Merge("main", "/x/y", "1"))
		ok(t, p.Delete("main", "/x/y"))
	}
	next(t, p, ydbx.Changed)
	ok(t, p.Merge("main", "/x/y", "2"))
}

func TestCall(t *testing.T) {
	h := startHub(t)
	p, ui := h.peer(t, "p"), h.peer(t, "ui")
	register(t, p, "/x", asOwner())
	served := make(chan ydbx.Event, 2)
	go func() {
		for range 2 {
			call := next(t, p, ydbx.Called)
			served <- call
			if strings.Contains(call.YAML, "no") {
				refused(t, p.RespondError(call, "nonsense", "no"), ydbx.ErrInvalid, "")
				ok(t, p.RespondError(call, "denied", "not today"))
			} else {
				ok(t, p.Respond(call, "done"))
			}
		}
	}()
	reply, err := ui.Call("main", "/x", "yes", time.Second*5)
	ok(t, err)
	if !strings.HasPrefix(reply, "done") {
		t.Fatal(reply)
	}
	_, err = ui.Call("main", "/x", "no", time.Second*5)
	refused(t, err, ydbx.ErrRemote, "denied")
	call := <-served
	if call.Path != "/x" || call.Datastore != "main" || call.From == "" || call.Timeout <= 0 {
		t.Fatalf("%+v", call)
	}
	<-served
	_, err = ui.Call("main", "/nobody", "", time.Second*5)
	refused(t, err, ydbx.ErrRemote, "no_owner")
	_, err = ui.Call("main", "/x", "", 200*time.Millisecond)
	refused(t, err, ydbx.ErrRemote, "timeout")
	next(t, p, ydbx.Cancelled)
	refused(t, p.Respond(ydbx.Event{}, ""), ydbx.ErrInvalid, "")
}

func TestAGetAsksTheOwnerForFreshData(t *testing.T) {
	h := startHub(t)
	p, ui := h.peer(t, "p"), h.peer(t, "ui")
	register(t, p, "/stats", asRefresher(time.Millisecond))
	giveData(t, p, "")
	// the hub lists the time
	peers, err := ui.ListPeers("p")
	ok(t, err)
	if got := peers[0].Registrations[0].Refresh; got != time.Millisecond {
		t.Fatalf("%v", got)
	}
	go func() {
		for n := range 2 {
			r := next(t, p, ydbx.Get)
			if r.Path != "/stats" || r.Datastore != "main" || r.HasYAML || r.Initial || len(r.Paths) != 1 {
				t.Errorf("%+v", r)
			}
			if n == 0 {
				ok(t, p.Respond(r, "stats: {rx: 5}"))
			} else {
				ok(t, p.RespondError(r, "denied", "no counters"))
			}
		}
	}()
	c, err := ui.Get("main", "/stats")
	ok(t, err)
	if !strings.Contains(c.YAML, "rx: 5") || len(c.Unrefreshed) != 0 {
		t.Fatalf("%+v", c)
	}
	time.Sleep(150 * time.Millisecond)
	c, err = ui.GetWithin("main", "/stats", 2*time.Second)
	ok(t, err)
	if !strings.Contains(c.YAML, "rx: 5") || len(c.Unrefreshed) != 1 || c.Unrefreshed[0] != "/stats" {
		t.Fatalf("%+v", c)
	}
	_, err = ui.GetWithin("main", "/stats", time.Microsecond)
	refused(t, err, ydbx.ErrRemote, "bad_value")
	// a negative Refresh is refused, not an owner without refresh
	_, err = p.Register("main", "/neg", asRefresher(-time.Second))
	refused(t, err, ydbx.ErrInvalid, "")
	_, _, err = p.Start(ydbx.Request{
		Kind: ydbx.ReqRegister, Datastore: "main", Path: "/neg",
		Registration: asRefresher(-time.Second),
	})
	refused(t, err, ydbx.ErrInvalid, "")
	_, reply, err := p.Start(ydbx.Request{
		Kind: ydbx.ReqRegister, Datastore: "main", Path: "/other",
		Registration: asRefresher(time.Second),
	})
	ok(t, err)
	ok(t, wait(t, reply).Err)
}

// owner makes an owner of /x and a caller. The owner gave its data, and it has no
// event that waits.
func owner(t *testing.T) (p, ui *ydbx.Peer) {
	t.Helper()
	h := startHub(t)
	p, ui = h.peer(t, "p"), h.peer(t, "ui")
	register(t, p, "/x", asOwner())
	giveData(t, p, "")
	return p, ui
}

type result struct {
	reply string
	err   error
}

func start(ctx context.Context, ui *ydbx.Peer) <-chan result {
	done := make(chan result, 1)
	go func() {
		reply, err := ui.CallContext(ctx, "main", "/x", "q")
		done <- result{reply, err}
	}()
	return done
}

func TestCallContext(t *testing.T) {
	p, ui := owner(t)
	done := start(context.Background(), ui)
	call := next(t, p, ydbx.Called)
	if call.Timeout != 5*time.Second {
		t.Fatal("not the default timeout:", call.Timeout)
	}
	ok(t, p.Respond(call, "done"))
	if r := <-done; r.err != nil || !strings.HasPrefix(r.reply, "done") {
		t.Fatalf("%+v", r)
	}
}

func TestTheDeadlineOfTheContextIsTheTimeoutOfTheCall(t *testing.T) {
	p, ui := owner(t)
	ctx, cancel := context.WithTimeout(context.Background(), 300*time.Millisecond)
	defer cancel()
	done := start(ctx, ui)
	call := next(t, p, ydbx.Called)
	if call.Timeout <= 0 || call.Timeout > 300*time.Millisecond {
		t.Fatal(call.Timeout)
	}
	r := <-done
	// the hub or the context ends it, whichever is first
	if !errors.Is(r.err, ydbx.ErrRemote) && !errors.Is(r.err, ydbx.ErrTimeout) {
		t.Fatal(r.err)
	}
	if !errors.Is(r.err, context.DeadlineExceeded) {
		t.Fatal(r.err)
	}
	next(t, p, ydbx.Cancelled)
}

func TestACancelledContextSendsNothing(t *testing.T) {
	p, ui := owner(t)
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	if r := <-start(ctx, ui); !errors.Is(r.err, context.Canceled) {
		t.Fatal(r.err)
	}
	quiet(t, p)
}

func TestCancelEndsACallThatWasSent(t *testing.T) {
	p, ui := owner(t)
	ctx, cancel := context.WithCancel(context.Background())
	done := start(ctx, ui)
	call := next(t, p, ydbx.Called)
	cancel()
	select {
	case r := <-done:
		if !errors.Is(r.err, context.Canceled) {
			t.Fatal(r.err)
		}
	case <-time.After(time.Second):
		t.Fatal("the cancel did not end the wait")
	}
	if next(t, p, ydbx.Cancelled).ID != call.ID {
		t.Fatal("another call")
	}
}

func TestACallDoesNotStopOtherCalls(t *testing.T) {
	p, ui := owner(t)
	first := start(context.Background(), ui)
	call := next(t, p, ydbx.Called)
	_, err := ui.Get("main", "/x")
	ok(t, err)
	second := start(context.Background(), ui)
	ok(t, p.Respond(next(t, p, ydbx.Called), "two"))
	if r := <-second; r.err != nil || !strings.HasPrefix(r.reply, "two") {
		t.Fatalf("%+v", r)
	}
	ok(t, p.Respond(call, "one"))
	if r := <-first; r.err != nil || !strings.HasPrefix(r.reply, "one") {
		t.Fatalf("%+v", r)
	}
}

func wait(t *testing.T, reply <-chan ydbx.Reply) ydbx.Reply {
	t.Helper()
	select {
	case r := <-reply:
		return r
	case <-time.After(10 * time.Second):
		t.Fatal("no reply")
		return ydbx.Reply{}
	}
}

func TestStartGivesEachRequestItsAnswer(t *testing.T) {
	h := startHub(t)
	p, ui := h.peer(t, "p"), h.peer(t, "ui")
	done := func(r ydbx.Request) ydbx.Reply {
		t.Helper()
		_, reply, err := p.Start(r)
		ok(t, err)
		got := wait(t, reply)
		ok(t, got.Err)
		return got
	}
	own, reply, err := p.Start(ydbx.Request{Kind: ydbx.ReqRegister, Datastore: "main", Path: "/x",
		Registration: asOwner()})
	ok(t, err)
	ok(t, wait(t, reply).Err)
	done(ydbx.Request{Kind: ydbx.ReqEdit, Datastore: "main",
		Changes: []ydbx.Change{{Op: ydbx.OpMerge, Path: "/x/y", YAML: "1"}}})
	done(ydbx.Request{Kind: ydbx.ReqEvent, Datastore: "main", Path: "/x", YAML: "alarm"})
	for _, kind := range []ydbx.RequestKind{ydbx.ReqLock, ydbx.ReqUnlock} {
		done(ydbx.Request{Kind: kind, Datastore: "shared"})
	}
	for _, kind := range []ydbx.RequestKind{ydbx.ReqValidate, ydbx.ReqCommit, ydbx.ReqDiscard} {
		done(ydbx.Request{Kind: kind, Datastore: "candidate"})
	}
	c := done(ydbx.Request{Kind: ydbx.ReqGet, Datastore: "main", Path: "/x/y"}).Content
	if !c.Found || !strings.HasPrefix(c.YAML, "1") {
		t.Fatalf("%+v", c)
	}
	if peers := done(ydbx.Request{Kind: ydbx.ReqListPeers, Name: "ui"}).Peers; len(peers) != 1 || peers[0].ID != ui.ID() {
		t.Fatalf("%+v", peers)
	}
	done(ydbx.Request{Kind: ydbx.ReqRegister, Datastore: "main", Path: "/x/**",
		Registration: ydbx.Registration{Subscriber: true}})
	synced := next(t, p, ydbx.Synced).Reg
	done(ydbx.Request{Kind: ydbx.ReqUnregister, Reg: synced})
	done(ydbx.Request{Kind: ydbx.ReqUnregister, Reg: own})
	_, reply, err = p.Start(ydbx.Request{Kind: ydbx.ReqUnlock, Datastore: "shared"})
	ok(t, err)
	refused(t, wait(t, reply).Err, ydbx.ErrRemote, "lock_denied")
}

func TestStartAndCancel(t *testing.T) {
	p, ui := owner(t)
	call := ydbx.Request{Kind: ydbx.ReqCall, Datastore: "main", Path: "/x"}
	id, reply, err := ui.Start(call)
	ok(t, err)
	next(t, p, ydbx.Called)
	ok(t, ui.Cancel(id))
	if _, open := <-reply; open {
		t.Fatal("a cancelled call has a reply")
	}
	if next(t, p, ydbx.Cancelled).ID != id {
		t.Fatal("another call")
	}
	ok(t, ui.Cancel(id))
	get, answer, err := ui.Start(ydbx.Request{Kind: ydbx.ReqGet, Datastore: "main", Path: "/x"})
	ok(t, err)
	// the reply can be here already, and then the id does not wait
	if err := ui.Cancel(get); err != nil {
		refused(t, err, ydbx.ErrInvalid, "")
	}
	ok(t, wait(t, answer).Err)
	_, _, err = ui.Start(ydbx.Request{Kind: 99})
	refused(t, err, ydbx.ErrInvalid, "")
	_, _, err = ui.Start(ydbx.Request{Kind: ydbx.ReqGet, Datastore: "a\x00b"})
	refused(t, err, ydbx.ErrInvalid, "")
	ui.Close()
	_, _, err = ui.Start(call)
	refused(t, err, ydbx.ErrInvalid, "")
}

func TestCloseEndsTheRequestsThatWait(t *testing.T) {
	p, ui := owner(t)
	_, reply, err := ui.Start(ydbx.Request{Kind: ydbx.ReqCall, Datastore: "main", Path: "/x"})
	ok(t, err)
	next(t, p, ydbx.Called)
	ui.Close()
	refused(t, wait(t, reply).Err, ydbx.ErrNotConnected, "")
}

func TestAQuietPeerKeepsItsLease(t *testing.T) {
	h := startHub(t)
	p, err := ydbx.Connect(h.addr, "quiet", &ydbx.Options{Lease: time.Second})
	ok(t, err)
	defer p.Close()
	register(t, p, "/x", ydbx.Registration{Owner: true, Handles: []ydbx.Handle{ydbx.HandleCall},
		OnLost: ydbx.OnLostRemove})
	ok(t, p.Merge("main", "/x", "1"))
	time.Sleep(2500 * time.Millisecond)
	c, err := h.peer(t, "ui").Get("main", "/x")
	ok(t, err)
	if !c.Found {
		t.Fatal("the hub dropped the peer")
	}
}

func TestAHubThatGoesAway(t *testing.T) {
	h := startHub(t)
	p := h.peer(t, "p")
	if p.Err() != nil {
		t.Fatal(p.Err())
	}
	h.stop()
	select {
	case e, open := <-p.Events():
		if open {
			t.Fatalf("%+v", e)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("the channel stays open")
	}
	refused(t, p.Err(), ydbx.ErrNotConnected, "")
	refused(t, p.Merge("main", "/x", "1"), ydbx.ErrNotConnected, "")
}

// The examples of Go and of C work with each other.
func TestExamples(t *testing.T) {
	dir := t.TempDir()
	build := func(name string, cmd *exec.Cmd) string {
		cmd.Stderr = os.Stderr
		ok(t, cmd.Run())
		return filepath.Join(dir, name)
	}
	goProgram := func(name string) string {
		out := filepath.Join(dir, "go-"+name)
		return build("go-"+name, exec.Command("go", "build", "-o", out, "./examples/"+name))
	}
	cProgram := func(name string) string {
		out := filepath.Join(dir, "c-"+name)
		args := []string{"-std=c11", "-D_DEFAULT_SOURCE", "-I../include", "-o", out,
			"../examples/" + name + ".c"}
		args = append(args, strings.Fields(os.Getenv("CGO_LDFLAGS"))...)
		return build("c-"+name, exec.Command("cc", append(args, "-lydbx")...))
	}
	pairs := [][2]string{
		{goProgram("owner"), goProgram("subscriber")},
		{goProgram("owner"), cProgram("subscriber")},
		{cProgram("owner"), goProgram("subscriber")},
	}
	for _, pair := range pairs {
		h := startHub(t)
		owner := exec.Command(pair[0], h.addr)
		stdout, err := owner.StdoutPipe()
		ok(t, err)
		ok(t, owner.Start())
		t.Cleanup(func() { _ = owner.Process.Kill() })
		line, err := bufio.NewReader(stdout).ReadString('\n')
		ok(t, err)
		if line != "ready\n" {
			t.Fatal(line)
		}
		out, err := exec.Command(pair[1], h.addr).Output()
		ok(t, err)
		want := "level before: 1\nreply: done\nchange: /demo/level = 5\n"
		if string(out) != want {
			t.Fatalf("%v: %q", pair, out)
		}
		h.stop()
		// an owner whose hub is gone ends with a failure
		if err := owner.Wait(); owner.ProcessState.ExitCode() != 1 {
			t.Fatal(pair[0], err)
		}
	}
}

// A register request that does not set OnLost keeps the data as stale, as in the other
// languages. OnLostRemove removes it.
func TestOnLostOfARegisterRequest(t *testing.T) {
	for _, c := range []struct {
		name   string
		onLost ydbx.OnLost
		kept   bool
	}{{"not set", ydbx.OnLost(0), true}, {"remove", ydbx.OnLostRemove, false}} {
		t.Run(c.name, func(t *testing.T) {
			// the peer of `owner` has `/x`: this request is for another path
			p, ui := owner(t)
			_, reply, err := p.Start(ydbx.Request{Kind: ydbx.ReqRegister, Datastore: "main", Path: "/z",
				Registration: ydbx.Registration{Owner: true, OnLost: c.onLost}})
			ok(t, err)
			ok(t, wait(t, reply).Err)
			ok(t, p.Merge("main", "/z/y", "1"))
			_, err = ui.Register("main", "/z/**", ydbx.Registration{Subscriber: true, NoInitial: true})
			ok(t, err)
			p.Close()
			if c.kept {
				next(t, ui, ydbx.Stale)
			} else {
				next(t, ui, ydbx.Changed)
			}
			got, err := ui.Get("main", "/z/y")
			ok(t, err)
			if got.Found != c.kept {
				t.Fatalf("%+v", got)
			}
		})
	}
}

// The local data of a peer (docs/local-data-design.md).
func TestLocalData(t *testing.T) {
	p := startHub(t).peer(t, "p")
	// an owner without the copy of its data: the test is about a subscription
	own := asOwner()
	own.NoLocal = true
	register(t, p, "/x", own)
	ok(t, p.Merge("main", "/x/if[name=e0]/mtu", "1500"))
	_, err := p.Read("main", "/x")
	refused(t, err, ydbx.ErrInvalid, "")
	// with NoLocal, the peer keeps nothing
	plain, err := p.Register("main", "/x/**", ydbx.Registration{Subscriber: true, NoLocal: true})
	ok(t, err)
	_, err = p.Read("main", "/x")
	refused(t, err, ydbx.ErrInvalid, "")
	ok(t, p.Unregister(plain))
	sub, err := p.Register("main", "/x/**", ydbx.Registration{Subscriber: true})
	ok(t, err)
	// the data is there when the edit returns
	ok(t, p.Merge("main", "/x", "if: [{name: e0, up: true}, {name: e1}]"))
	c, err := p.Read("main", "/x/if[name=e0]")
	ok(t, err)
	if !c.Found || !strings.Contains(c.YAML, "mtu: 1500") || !strings.Contains(c.YAML, "up:") || len(c.Stale) != 0 {
		t.Fatalf("%+v", c)
	}
	hub, err := p.Get("main", "/x")
	ok(t, err)
	local, err := p.Read("main", "/x")
	ok(t, err)
	if local.YAML != hub.YAML {
		t.Fatalf("%q is not %q", local.YAML, hub.YAML)
	}
	none, err := p.Read("main", "/x/none")
	ok(t, err)
	if none.Found {
		t.Fatalf("%+v", none)
	}
	_, err = p.Register("main", "y", ydbx.Registration{Subscriber: true})
	refused(t, err, ydbx.ErrInvalid, "")
	// a second registration can have the same data
	second, err := p.Register("main", "/x/if", ydbx.Registration{Subscriber: true})
	ok(t, err)
	ok(t, p.Unregister(second))
	_, err = p.Register("nothing", "/y", ydbx.Registration{Subscriber: true})
	refused(t, err, ydbx.ErrRemote, "bad_value")
	for _, path := range []string{"/y", "/x/*", "x"} {
		_, err = p.Read("main", path)
		refused(t, err, ydbx.ErrInvalid, "")
	}
	// a request of Start keeps data too
	_, reply, err := p.Start(ydbx.Request{Kind: ydbx.ReqRegister, Datastore: "main", Path: "/z",
		Registration: ydbx.Registration{Subscriber: true}})
	ok(t, err)
	ok(t, wait(t, reply).Err)
	_, err = p.Read("main", "/z")
	ok(t, err)
	ok(t, p.Unregister(sub))
	_, err = p.Read("main", "/x")
	refused(t, err, ydbx.ErrInvalid, "")
}
