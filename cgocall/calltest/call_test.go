// Copyright 2024 ihciah. All Rights Reserved.

package calltest

import (
	"testing"
	"unsafe"

	"github.com/ihciah/rust2go/cgocall"
)

// The generated bindings pass pointers to Go memory that holds Go pointers.
// This must work with cgo's default pointer check, so do not run this test
// with GODEBUG=cgocheck=0.
func TestArgsHoldingGoPointers(t *testing.T) {
	a, b, c := new(uintptr), new(uintptr), new(uintptr)
	pa, pb, pc := unsafe.Pointer(&a), unsafe.Pointer(&b), unsafe.Pointer(&c)

	cgocall.CallFuncG0P1(Inc1, pa)
	cgocall.CallFuncG0P2(Inc2, pa, pb)
	cgocall.CallFuncG0P3(Inc3, pa, pb, pc)
	cgocall.CallFuncP1(Inc1, pa)
	cgocall.CallFuncP2(Inc2, pa, pb)
	cgocall.CallFuncP3(Inc3, pa, pb, pc)

	if *a != 6 || *b != 4 || *c != 2 {
		t.Fatalf("got %d, %d, %d, want 6, 4, 2", *a, *b, *c)
	}
}
