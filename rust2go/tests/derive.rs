// Copyright 2024 ihciah. All Rights Reserved.

//! `#[derive(R2G)]` emits an `unsafe impl`, which must stay usable in crates
//! that forbid unsafe code.
#![forbid(unsafe_code)]

use rust2go::{FromRef, MemType, ToRef, R2G};

// Without `repr(C)`, rustc is free to move `b` in front of `a`.
#[derive(R2G, Debug, PartialEq)]
struct Reordered {
    a: u8,
    b: u32,
    c: u8,
}

#[derive(R2G, Debug, PartialEq)]
#[repr(C)]
struct InOrder {
    a: u8,
    b: u32,
}

// Go does not know about the alignment, so the ref struct must not have it.
#[derive(R2G, Debug, PartialEq)]
#[repr(C, align(16))]
struct OverAligned {
    a: u8,
}

#[derive(R2G, Debug, PartialEq)]
struct Nested {
    // 12 bytes in the buffer: `names` must be aligned nevertheless.
    reordered: Vec<Reordered>,
    names: Vec<String>,
    in_order: Option<InOrder>,
    over_aligned: Vec<OverAligned>,
}

#[test]
fn nested_struct_roundtrip() {
    let value = Nested {
        reordered: vec![Reordered { a: 1, b: 2, c: 3 }],
        names: vec!["a".to_string(), String::new()],
        in_order: Some(InOrder { a: 4, b: 5 }),
        over_aligned: vec![OverAligned { a: 6 }, OverAligned { a: 7 }],
    };
    let (_buf, ref_) = value.calc_ref();
    assert_eq!(Nested::from_ref(&ref_), value);
}

#[test]
fn repr_c_struct_list_is_passed_in_place() {
    assert!(matches!(InOrder::MEM_TYPE, MemType::Primitive));
    let list = vec![InOrder { a: 1, b: 2 }, InOrder { a: 3, b: 4 }];
    assert_eq!(list.calc_size(), 0);
    let (_buf, ref_) = list.calc_ref();
    assert_eq!(Vec::<InOrder>::from_ref(&ref_), list);
}
