// A provider. It owns /demo of the datastore `main`, and a call sets /demo/level. It works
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
	check(peer.Merge("main", "/demo", "{level: 1}"))
	fmt.Println("ready")

	for event := range peer.Events() {
		if event.Kind != ydbx.Called {
			continue
		}
		if !event.HasYAML {
			check(peer.RespondError(event, "bad_value", "no level"))
			continue
		}
		check(peer.Merge("main", "/demo/level", event.YAML))
		check(peer.Respond(event, "done"))
	}
	// the channel is closed: the connection is lost
	check(peer.Err())
}
