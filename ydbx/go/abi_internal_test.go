package ydbx

import (
	"errors"
	"testing"
)

func TestTheLibraryHasTheABIVersionOfTheHeader(t *testing.T) {
	if err := abiMatches(12, 12); err != nil {
		t.Fatal(err)
	}
	err := abiMatches(13, 12)
	if !errors.Is(err, ErrFailed) {
		t.Fatalf("a library with another ABI version is refused, got %v", err)
	}
}
