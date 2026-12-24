// Copyright 2024 ihciah. All Rights Reserved.

// Package cgocall calls C ABI functions by address through cgo.
//
// Arguments may point to Go memory that itself holds Go pointers, as the
// generated bindings do: a response struct points to string and slice data.
// cgo's pointer check (cgocheck=1) aborts on such arguments, so they are
// passed to C as integers. In exchange, the caller must ensure what the check
// cannot see:
//   - the callee does not keep any pointer after it returns;
//   - memory that is reachable only through hidden pointers, such as pointers
//     stored in a []byte, stays alive until the call returns, for example with
//     runtime.KeepAlive.
package cgocall

/*
#include <stdint.h>

static inline void call0(const void *f) {
	((void (*)(void))f)();
}
static inline void call1(const void *f, uintptr_t arg0) {
	((void (*)(const void*))f)((const void*)arg0);
}
static inline void call2(const void *f, uintptr_t arg0, uintptr_t arg1) {
	((void (*)(const void*, const void*))f)((const void*)arg0, (const void*)arg1);
}
static inline void call3(const void *f, uintptr_t arg0, uintptr_t arg1, uintptr_t arg2) {
	((void (*)(const void*, const void*, const void*))f)((const void*)arg0, (const void*)arg1, (const void*)arg2);
}
*/
import "C"

import "unsafe"

// The uintptrescapes directive forces the memory behind the arguments onto
// the heap, where it does not move, and keeps it alive during the call.

//go:uintptrescapes
func call1(fn unsafe.Pointer, arg0 uintptr) {
	C.call1(fn, C.uintptr_t(arg0))
}

//go:uintptrescapes
func call2(fn unsafe.Pointer, arg0, arg1 uintptr) {
	C.call2(fn, C.uintptr_t(arg0), C.uintptr_t(arg1))
}

//go:uintptrescapes
func call3(fn unsafe.Pointer, arg0, arg1, arg2 uintptr) {
	C.call3(fn, C.uintptr_t(arg0), C.uintptr_t(arg1), C.uintptr_t(arg2))
}

func CallFuncG0P0(fn unsafe.Pointer) {
	C.call0(fn)
}

func CallFuncG0P1(fn, arg0 unsafe.Pointer) {
	call1(fn, uintptr(arg0))
}

func CallFuncG0P2(fn, arg0, arg1 unsafe.Pointer) {
	call2(fn, uintptr(arg0), uintptr(arg1))
}

func CallFuncG0P3(fn, arg0, arg1, arg2 unsafe.Pointer) {
	call3(fn, uintptr(arg0), uintptr(arg1), uintptr(arg2))
}

func CallFuncP0(fn unsafe.Pointer) {
	C.call0(fn)
}

func CallFuncP1(fn, arg0 unsafe.Pointer) {
	call1(fn, uintptr(arg0))
}

func CallFuncP2(fn, arg0, arg1 unsafe.Pointer) {
	call2(fn, uintptr(arg0), uintptr(arg1))
}

func CallFuncP3(fn, arg0, arg1, arg2 unsafe.Pointer) {
	call3(fn, uintptr(arg0), uintptr(arg1), uintptr(arg2))
}
