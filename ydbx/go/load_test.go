package ydbx_test

import (
	"strings"
	"testing"
	"time"

	ydbx "github.com/neoul/ydb-rs/ydbx/go"
)

// giveData answers the first Get of the hub for a new owner registration of `p` with `yaml`. An
// empty yaml tells that the owner has no data. It waits for the result. After it, the paths
// of the registration are open for the other peers (docs/owner-load-design.md). The other
// events of that time are lost.
func giveData(t *testing.T, p *ydbx.Peer, yaml string) {
	t.Helper()
	ok(t, p.Respond(next(t, p, ydbx.Get), yaml))
	if told := next(t, p, ydbx.LoadResult); told.Code != "" {
		t.Fatalf("%+v", told)
	}
}

// keepData is giveData for an owner whose data is what the hub has in `datastore` now.
func keepData(t *testing.T, p *ydbx.Peer, datastore string) {
	t.Helper()
	now, err := p.Get(datastore, "/")
	ok(t, err)
	giveData(t, p, now.YAML)
}

// answerGet answers `e` with the data that the peer held before it connected again, if
// `e` is a Get. After the first registration, that is no data.
func answerGet(t *testing.T, p *ydbx.Peer, e ydbx.Event) {
	t.Helper()
	if e.Kind == ydbx.Get {
		ok(t, p.Respond(e, e.YAML))
	}
}

// load makes an owner of `path` in `running` that answers its first Get with `yaml`. The result
// is the event LoadResult (docs/owner-load-design.md).
func load(t *testing.T, p *ydbx.Peer, path, yaml string) ydbx.Event {
	t.Helper()
	// each owner gets the Get: the registration names no handle for it
	reg, err := p.Register("running", path, ydbx.Registration{Owner: true})
	ok(t, err)
	asked := next(t, p, ydbx.Get)
	if asked.Reg != reg || asked.Datastore != "running" || asked.Path != path {
		t.Fatalf("%+v", asked)
	}
	// only a Get after the peer connected again has the data that the peer held
	if asked.From == "" || asked.Timeout <= 0 || asked.HasYAML {
		t.Fatalf("%+v", asked)
	}
	if !asked.Initial || len(asked.Paths) != 1 || asked.Paths[0] != path {
		t.Fatalf("%+v", asked)
	}
	ok(t, p.Respond(asked, yaml))
	told := next(t, p, ydbx.LoadResult)
	if told.Reg != reg || told.Datastore != "running" {
		t.Fatalf("%+v", told)
	}
	return told
}

func TestTheHubHasTheDataOfAnOwnerAfterItsAnswerToLoad(t *testing.T) {
	h := startHub(t)
	p, ui := h.peer(t, "p"), h.peer(t, "ui")
	told := load(t, p, "/sys/host", "sys: {host: r1}")
	if told.Code != "" || told.Message != "" || len(told.Warnings) != 0 {
		t.Fatalf("%+v", told)
	}
	c, err := ui.Get("running", "/sys/host")
	ok(t, err)
	if !strings.Contains(c.YAML, "r1") {
		t.Fatalf("%+v", c)
	}
	// the get and the apply have no handle in the summary of the peer
	peers, err := ui.ListPeers("p")
	ok(t, err)
	if got := peers[0].Registrations[0].Handles; len(got) != 0 {
		t.Fatalf("%v", got)
	}
}

func TestDataOfALoadThatTheSchemaRefusesIsToldAndThePathStaysClosed(t *testing.T) {
	h := startHub(t)
	p, ui := h.peer(t, "p"), h.peer(t, "ui")
	told := load(t, p, "/sys/note", "sys: {note: [1, 2]}")
	if told.Code != "invalid" || told.Message == "" {
		t.Fatalf("%+v", told)
	}
	refused(t, ui.Merge("running", "/sys/note", "n1"), ydbx.ErrRemote, "owner_lost")
}

func TestTheAnswerToALoadReplacesTheDataOfTheHub(t *testing.T) {
	h := startHub(t)
	p, ui := h.peer(t, "p"), h.peer(t, "ui")
	ok(t, ui.Merge("main", "/x", "{a: 1, b: 2}"))
	reg := register(t, p, "/x", ydbx.Registration{Owner: true})
	giveData(t, p, "x: {a: 3}")
	c, err := ui.Get("main", "/x")
	ok(t, err)
	if !strings.Contains(c.YAML, "a: 3") || strings.Contains(c.YAML, "b:") {
		t.Fatalf("%+v", c)
	}
	// an answer without data deletes the data
	ok(t, p.Unregister(reg))
	register(t, p, "/x", ydbx.Registration{Owner: true})
	giveData(t, p, "")
	c, err = ui.Get("main", "/x")
	ok(t, err)
	if c.Found {
		t.Fatalf("%+v", c)
	}
}

func TestAnErrorAnswerToALoadKeepsThePathClosed(t *testing.T) {
	h := startHub(t)
	p, ui := h.peer(t, "p"), h.peer(t, "ui")
	register(t, p, "/x", ydbx.Registration{Owner: true})
	ok(t, p.RespondError(next(t, p, ydbx.Get), "denied", "no data now"))
	if told := next(t, p, ydbx.LoadResult); told.Code != "denied" {
		t.Fatalf("%+v", told)
	}
	refused(t, ui.Merge("main", "/x/v", "1"), ydbx.ErrRemote, "owner_lost")
	// the owner itself can write
	ok(t, p.Merge("main", "/x/v", "1"))
}

func TestAWriteOfAnotherPeerGoesToTheOwnerAfterItsLoad(t *testing.T) {
	h := startHub(t)
	p, ui := h.peer(t, "p"), h.peer(t, "ui")
	register(t, p, "/x", ydbx.Registration{Owner: true})
	// until the owner answers its load, its path is closed for the other peers
	refused(t, ui.Merge("main", "/x/v", "1"), ydbx.ErrRemote, "owner_lost")
	giveData(t, p, "")
	write := func() <-chan ydbx.Reply {
		t.Helper()
		_, reply, err := ui.Start(ydbx.Request{Kind: ydbx.ReqEdit, Datastore: "main",
			Edits: []ydbx.Edit{{Op: ydbx.OpMerge, Path: "/x/v", YAML: "1"}}})
		ok(t, err)
		return reply
	}
	// an owner that accepts no change of the other peers answers the apply with an error
	reply := write()
	asked := next(t, p, ydbx.Applied)
	if asked.Back || len(asked.Changes) != 1 || asked.Changes[0].Path != "/x" {
		t.Fatalf("%+v", asked)
	}
	ok(t, p.RespondError(asked, "denied", "not from you"))
	refused(t, wait(t, reply).Err, ydbx.ErrRemote, "denied")
	reply = write()
	ok(t, p.Respond(next(t, p, ydbx.Applied), ""))
	ok(t, wait(t, reply).Err)
	c, err := ui.Get("main", "/x/v")
	ok(t, err)
	if !c.Found {
		t.Fatalf("%+v", c)
	}
	// an owner that does not answer the apply makes the change fail
	change := []ydbx.Edit{{Op: ydbx.OpMerge, Path: "/x/v", YAML: "2"}}
	refused(t, ui.EditWithin("main", change, 100*time.Millisecond), ydbx.ErrRemote, "timeout")
}

func TestThePathOfAnOwnerThatIsLostStaysClosed(t *testing.T) {
	h := startHub(t)
	ui := h.peer(t, "ui")
	p, err := ydbx.Connect(h.addr, "p", nil)
	ok(t, err)
	register(t, p, "/x", ydbx.Registration{Owner: true})
	giveData(t, p, "")
	// the owner goes without Unregister
	p.Close()
	for end := time.Now().Add(5 * time.Second); ; time.Sleep(10 * time.Millisecond) {
		peers, err := ui.ListPeers("p")
		ok(t, err)
		if len(peers) == 0 {
			break
		}
		if time.Now().After(end) {
			t.Fatal("the hub has the peer")
		}
	}
	refused(t, ui.Merge("main", "/x/v", "1"), ydbx.ErrRemote, "owner_lost")
	// an owner with another name at that path does not open it
	q := h.peer(t, "q")
	register(t, q, "/x", ydbx.Registration{Owner: true})
	giveData(t, q, "")
	refused(t, ui.Merge("main", "/x/v", "1"), ydbx.ErrRemote, "owner_lost")
	// a peer with the name of the lost owner opens it with its load
	again := h.peer(t, "p")
	register(t, again, "/x", ydbx.Registration{Owner: true})
	giveData(t, again, "")
	change := []ydbx.Edit{{Op: ydbx.OpMerge, Path: "/x/v", YAML: "1"}}
	refused(t, ui.EditWithin("main", change, 100*time.Millisecond), ydbx.ErrRemote, "timeout")
}
