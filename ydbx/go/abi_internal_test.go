package ydbx

import (
	"errors"
	"testing"
)

func TestTheLibraryHasTheABIVersionOfTheHeader(t *testing.T) {
	if err := abiMatches(13, 13); err != nil {
		t.Fatal(err)
	}
	err := abiMatches(14, 13)
	if !errors.Is(err, ErrFailed) {
		t.Fatalf("a library with another ABI version is refused, got %v", err)
	}
}
