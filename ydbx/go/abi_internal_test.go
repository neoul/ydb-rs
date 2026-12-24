package ydbx

import (
	"errors"
	"testing"
)

func TestTheLibraryHasTheABIVersionOfTheHeader(t *testing.T) {
	if err := abiMatches(16, 16); err != nil {
		t.Fatal(err)
	}
	err := abiMatches(15, 16)
	if !errors.Is(err, ErrFailed) {
		t.Fatalf("a library with another ABI version is refused, got %v", err)
	}
}
