// A subscriber of the data of the owner: it reads, subscribes, calls and shows the change.
//
//	cargo build -p ydbx
//	cd ydbx/go
//	export CGO_LDFLAGS="-L$PWD/../../target/debug -Wl,-rpath,$PWD/../../target/debug"
//	go run ./examples/subscriber [hub address]
package main

import (
	"fmt"
	"log"
	"os"
	"strings"
	"time"

	ydbx "github.com/neoul/ydb-rs/ydbx/go"
)

func check(err error) {
	if err != nil {
		log.Fatal(err)
	}
}

// The text of a YAML scalar, without the end of line.
func line(yaml string) string {
	first, _, _ := strings.Cut(yaml, "\n")
	return first
}

func main() {
	log.SetFlags(0)
	addr := "unix-abstract://yhub"
	if len(os.Args) > 1 {
		addr = os.Args[1]
	}
	peer, err := ydbx.Connect(addr, "subscriber", nil)
	check(err)
	defer peer.Close()

	level, err := peer.Get("main", "/demo/level")
	check(err)
	if level.Found {
		fmt.Println("level before:", line(level.YAML))
	}
	_, err = peer.Register("main", "/demo/**",
		ydbx.Registration{Subscriber: true, NoInitial: true})
	check(err)
	reply, err := peer.Call("main", "/demo", "5", 5*time.Second)
	check(err)
	fmt.Println("reply:", line(reply))

	timeout := time.After(5 * time.Second)
	for {
		select {
		case event, open := <-peer.Events():
			if !open {
				log.Fatal(peer.Err())
			}
			if event.Kind == ydbx.Changed && event.HasYAML {
				fmt.Printf("change: %s = %s\n", event.Path, line(event.YAML))
				return
			}
		case <-timeout:
			log.Fatal("no change")
		}
	}
}
