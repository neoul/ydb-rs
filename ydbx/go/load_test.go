package ydbx_test

import (
	"strings"
	"testing"

	ydbx "github.com/neoul/ydb-rs/ydbx/go"
)

// load makes an owner of `path` in `running` that answers its Load with `yaml`. The result
// is the event Loaded (docs/owner-load-design.md).
func load(t *testing.T, p *ydbx.Peer, path, yaml string) ydbx.Event {
	t.Helper()
	handles := []ydbx.Handle{ydbx.HandleApply, ydbx.HandleLoad}
	reg, err := p.Register("running", path, ydbx.Registration{Owner: true, Handles: handles})
	ok(t, err)
	asked := next(t, p, ydbx.Load)
	if asked.Reg != reg || asked.Datastore != "running" || asked.Path != path {
		t.Fatalf("%+v", asked)
	}
	if asked.From == "" || asked.Timeout <= 0 || asked.HasYAML {
		t.Fatalf("%+v", asked)
	}
	ok(t, p.Respond(asked, yaml))
	told := next(t, p, ydbx.Loaded)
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
	// the summary of the peer has the handle
	peers, err := ui.ListPeers("p")
	ok(t, err)
	got := peers[0].Registrations[0].Handles
	if len(got) != 2 || got[0] != ydbx.HandleApply || got[1] != ydbx.HandleLoad {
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
