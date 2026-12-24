package ydbx_test

import (
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"sync/atomic"
	"syscall"
	"testing"
	"time"

	ydbx "github.com/neoul/ydb-rs/ydbx/go"
)

const module = `module s { namespace "urn:s"; prefix s;
  container sys { leaf host { type string; } leaf note { type string; } } }
`

var hubs atomic.Int32

type hub struct {
	addr string
	file string
	cmd  *exec.Cmd
}

// startHub starts a real yhub with `main`, `shared`, `running` and `candidate`.
func startHub(t *testing.T) *hub {
	t.Helper()
	file := filepath.Join(t.TempDir(), "s.yang")
	if err := os.WriteFile(file, []byte(module), 0o600); err != nil {
		t.Fatal(err)
	}
	h := &hub{addr: fmt.Sprintf("unix-abstract://ydbx-go-%d-%d", os.Getpid(), hubs.Add(1)), file: file}
	t.Cleanup(h.stop)
	h.start(t)
	return h
}

// start starts the hub at its address. It has no data.
func (h *hub) start(t *testing.T) {
	t.Helper()
	h.startWith(t, true)
}

// startWith starts the hub at its address. Without shared, it has no datastore `shared`.
func (h *hub) startWith(t *testing.T, shared bool) {
	t.Helper()
	file := h.file
	config := "schema=s,content=config"
	args := []string{"-l", h.addr, "--schema", "s=" + file, "-D", "main"}
	if shared {
		args = append(args, "-D", "shared")
	}
	args = append(args, "-D", "running:"+config, "-D", "candidate:"+config+",commit_to=running")
	h.cmd = exec.Command(os.Getenv("YHUB"), args...)
	// the hub does not stay when the test program ends without cleanup
	h.cmd.SysProcAttr = &syscall.SysProcAttr{Pdeathsig: syscall.SIGKILL}
	if err := h.cmd.Start(); err != nil {
		t.Fatal(err)
	}
	for end := time.Now().Add(5 * time.Second); ; {
		p, err := ydbx.Connect(h.addr, "probe", nil)
		if err == nil {
			p.Close()
			return
		}
		if time.Now().After(end) {
			t.Fatal(err)
		}
		time.Sleep(10 * time.Millisecond)
	}
}

func (h *hub) stop() {
	if h.cmd != nil {
		_ = h.cmd.Process.Kill()
		_ = h.cmd.Wait()
		h.cmd = nil
	}
}

func (h *hub) peer(t *testing.T, name string) *ydbx.Peer {
	t.Helper()
	p, err := ydbx.Connect(h.addr, name, nil)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(p.Close)
	return p
}
