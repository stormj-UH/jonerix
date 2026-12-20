// Signature checks for the exported C API.  Each line coerces an exported
// function to the type the shipped header declares; a Rust signature that
// drifts from the header (a bool where C reads an int, a usize where C
// passes an int) stops this module from compiling.

#![cfg(test)]

use crate::attr::*;
use crate::callback::*;
use crate::genl::*;
use crate::message::*;
use crate::socket::*;
use crate::types::*;
use core::ffi::{c_int, c_void};

type Attr = *const NlAttr;
type Hdr = *const NlMsgHdr;

#[test]
fn predicates_return_c_int() {
    let _: unsafe extern "C" fn(Attr, c_int) -> c_int = nla_ok;
    let _: unsafe extern "C" fn(Attr) -> c_int = nla_get_flag;
    let _: unsafe extern "C" fn(Attr) -> c_int = nla_is_nested;
    let _: unsafe extern "C" fn(Hdr, c_int) -> c_int = nlmsg_ok;
    let _: unsafe extern "C" fn(Hdr, c_int) -> c_int = nlmsg_valid_hdr;
    let _: unsafe extern "C" fn(Hdr, c_int) -> c_int = genlmsg_valid_hdr;
    let _: unsafe extern "C" fn(c_int) -> c_int = nl_has_capability;
    let _: unsafe extern "C" fn(*const c_void) -> c_int = crate::nl_addr_iszero;
    let _: unsafe extern "C" fn(*const c_void, c_int) -> c_int = crate::nl_addr_valid;
    let _: unsafe extern "C" fn(*const c_void) -> c_int = crate::nl_addr_shared;
}

#[test]
fn size_helpers_take_and_return_c_int() {
    let _: unsafe extern "C" fn(c_int) -> c_int = nlmsg_size;
    let _: unsafe extern "C" fn(c_int) -> c_int = nlmsg_total_size;
    let _: unsafe extern "C" fn(c_int) -> c_int = nlmsg_padlen;
    let _: unsafe extern "C" fn(c_int) -> c_int = nla_total_size;
    let _: unsafe extern "C" fn(c_int) -> c_int = nla_attr_size;
    let _: unsafe extern "C" fn(c_int) -> c_int = nla_padlen;
}

#[test]
fn message_api_matches_header() {
    let _: unsafe extern "C" fn(*mut NlMsg) = nlmsg_get;
    let _: unsafe extern "C" fn(*mut NlMsg) = nlmsg_free;
    let _: unsafe extern "C" fn(c_int, c_int) -> *mut NlMsg = nlmsg_alloc_simple;
    let _: unsafe extern "C" fn(*mut NlMsg, u32, u32, c_int, c_int, c_int) -> *mut NlMsgHdr =
        nlmsg_put;
    let _: unsafe extern "C" fn(*mut NlMsg, usize, usize) -> *mut c_void = nlmsg_reserve;
    let _: unsafe extern "C" fn(*mut NlMsg, *const c_void, usize, usize) -> c_int = nlmsg_append;
    let _: unsafe extern "C" fn(Hdr) -> c_int = nlmsg_datalen;
    let _: unsafe extern "C" fn(Hdr, c_int) -> c_int = nlmsg_attrlen;
    let _: unsafe extern "C" fn(Hdr, *mut c_int) -> *mut NlMsgHdr = nlmsg_next;
    let _: unsafe extern "C" fn(
        *mut NlMsg,
        u32,
        u32,
        c_int,
        c_int,
        c_int,
        u8,
        u8,
    ) -> *mut c_void = genlmsg_put;
    let _: unsafe extern "C" fn(*const GenlMsgHdr, c_int) -> c_int = genlmsg_attrlen;
}

#[test]
fn attribute_api_matches_header() {
    let _: unsafe extern "C" fn(Attr) -> c_int = nla_type;
    let _: unsafe extern "C" fn(Attr) -> c_int = nla_len;
    let _: unsafe extern "C" fn(Attr, *mut c_int) -> *mut NlAttr = nla_next;
    let _: unsafe extern "C" fn(*mut *mut NlAttr, c_int, Attr, c_int, *const c_void) -> c_int =
        nla_parse;
    let _: unsafe extern "C" fn(*mut *mut NlAttr, c_int, Attr, *const c_void) -> c_int =
        nla_parse_nested;
    let _: unsafe extern "C" fn(Attr, c_int, c_int, *const c_void) -> c_int = nla_validate;
    let _: unsafe extern "C" fn(*mut NlMsg, c_int, c_int, *const c_void) -> c_int = nla_put;
    let _: unsafe extern "C" fn(*mut NlMsg, c_int, i8) -> c_int = nla_put_s8;
    let _: unsafe extern "C" fn(Attr) -> i8 = nla_get_s8;
    let _: unsafe extern "C" fn(Attr) -> i32 = nla_get_s32;
    let _: unsafe extern "C" fn(Attr) -> i64 = nla_get_s64;
    let _: unsafe extern "C" fn(*mut NlMsg, c_int) -> *mut NlAttr = nla_nest_start;
    let _: unsafe extern "C" fn(*mut NlMsg, *mut NlAttr) -> c_int = nla_nest_end;
    let _: unsafe extern "C" fn(*mut c_void, Attr, c_int) -> c_int = nla_memcpy;
}

#[test]
fn socket_and_callback_api_matches_header() {
    let _: unsafe extern "C" fn(*mut NlSock, c_int) -> c_int = nl_connect;
    let _: unsafe extern "C" fn(*mut NlSock, *mut NlMsg) -> c_int = nl_send_auto;
    let _: unsafe extern "C" fn(*mut NlSock, *mut NlCb) -> c_int = nl_recvmsgs;
    let _: unsafe extern "C" fn(*const NlSock) -> c_int = nl_socket_get_fd;
    let _: unsafe extern "C" fn(*mut NlSock, c_int) -> c_int = nl_socket_add_membership;
    let _: unsafe extern "C" fn(*mut NlCb, c_int, u32, Option<NlRecvMsgCb>, *mut c_void) -> c_int =
        nl_cb_set;
    let _: unsafe extern "C" fn(*mut NlSock, *const u8) -> c_int = genl_ctrl_resolve;
    let _: unsafe extern "C" fn(*mut NlSock, *const u8, *const u8) -> c_int =
        genl_ctrl_resolve_grp;
}

#[test]
fn predicates_return_exactly_zero_or_one() {
    unsafe {
        let msg = nlmsg_alloc_simple(0x10, 0);
        assert!(!msg.is_null());
        assert_eq!(nla_put_flag(msg, 1), 0);
        let nest = nla_nest_start(msg, 2);
        assert!(!nest.is_null());
        assert_eq!(nla_put_u8(msg, 1, 1), 0);
        assert!(nla_nest_end(msg, nest) > 0);
        let hdr = nlmsg_hdr(msg);
        let head = nlmsg_data(hdr) as *const NlAttr;
        let len = nlmsg_datalen(hdr);

        let flag = nla_find(head, len, 1);
        let nested = nla_find(head, len, 2);
        assert_eq!(nla_get_flag(flag), 1);
        assert_eq!(nla_get_flag(core::ptr::null()), 0);
        assert_eq!(nla_is_nested(nested), 1);
        assert_eq!(nla_is_nested(flag), 0);
        assert_eq!(nla_ok(head, len), 1);
        assert_eq!(nla_ok(head, 2), 0);
        assert_eq!(nlmsg_ok(hdr, (*hdr).nlmsg_len as c_int), 1);
        assert_eq!(nlmsg_ok(hdr, 8), 0);
        assert_eq!(nlmsg_valid_hdr(hdr, 0), 1);
        assert_eq!(nl_has_capability(1), 0);

        // an attribute whose length runs past the buffer is not "ok"
        let mut raw = [0u8; 16];
        raw[..2].copy_from_slice(&0x0300u16.to_ne_bytes());
        assert_eq!(nla_ok(raw.as_ptr() as *const NlAttr, raw.len() as c_int), 0);

        nlmsg_free(msg);
    }
}

#[test]
fn nlmsg_get_takes_a_reference() {
    unsafe {
        let msg = nlmsg_alloc();
        assert!(!msg.is_null());
        nlmsg_get(msg);
        nlmsg_free(msg);
        assert_eq!((*nlmsg_hdr(msg)).nlmsg_len, NLMSG_HDRLEN as u32);
        nlmsg_free(msg);
    }
}
