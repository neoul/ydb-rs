// A provider. It owns /demo of the datastore `main`, and gives its data when the hub asks
// with a load (docs/owner-load-design.md). A call sets /demo/level. It works
// with the consumer of Go and with the examples of C, C++ and Python.
//
//	cargo build -p ydbx
//	cd ydbx/go
//	export CGO_LDFLAGS="-L$PWD/../../target/debug -Wl,-rpath,$PWD/../../target/debug"
//	go run ./examples/provider [hub address]
package main

import (
	"fmt"
	"log"
	"os"
	"strings"

	ydbx "github.com/neoul/ydb-rs/ydbx/go"
)

func check(err error) {
	if err != nil {
		log.Fatal(err)
	}
}

func main() {
	log.SetFlags(0)
	addr := "unix-abstract://yhub"
	if len(os.Args) > 1 {
		addr = os.Args[1]
	}
	peer, err := ydbx.Connect(addr, "provider", nil)
	check(err)
	defer peer.Close()
	// the data goes when this program goes
	_, err = peer.Register("main", "/demo", ydbx.Registration{
		Owner: true, Handles: []ydbx.Handle{ydbx.HandleCall}, OnLost: ydbx.OnLostRemove})
	check(err)
	level, ready := "1", false

	for event := range peer.Events() {
		switch event.Kind {
		case ydbx.Load:
			// The hub asks for all the data of the owner. The answer replaces the data of
			// the hub at /demo.
			check(peer.Respond(event, "demo: {level: "+level+"}"))
		case ydbx.Loaded:
			if event.Code != "" {
				log.Fatal(event.Message)
			}
			// the hub has the data, and /demo is open for the other peers
			if !ready {
				fmt.Println("ready")
				ready = true
			}
		case ydbx.Applied:
			// a change of another peer at /demo: only a call sets the level
			check(peer.RespondError(event, "denied", "use a call to set the level"))
		case ydbx.Called:
			if !event.HasYAML {
				check(peer.RespondError(event, "bad_value", "no level"))
				continue
			}
			check(peer.Merge("main", "/demo/level", event.YAML))
			level = strings.TrimSpace(event.YAML)
			check(peer.Respond(event, "done"))
		}
	}
	// the channel is closed: the connection is lost
	check(peer.Err())
}
