// Copyright 2024 ihciah. All Rights Reserved.

// Package calltest provides the C callees of the cgocall tests. They live in
// a non-test file because the go tool does not support cgo in test files.
package calltest

/*
#include <stdint.h>

void inc1(uintptr_t **a) { **a += 1; }
void inc2(uintptr_t **a, uintptr_t **b) { **a += 1; **b += 1; }
void inc3(uintptr_t **a, uintptr_t **b, uintptr_t **c) { **a += 1; **b += 1; **c += 1; }
*/
import "C"

import "unsafe"

// IncN increments the N integers that its arguments point to indirectly.
var (
	Inc1 = unsafe.Pointer(C.inc1)
	Inc2 = unsafe.Pointer(C.inc2)
	Inc3 = unsafe.Pointer(C.inc3)
)
