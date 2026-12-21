//! jcarp - CARP failover daemon.
//!
//! OpenBSD's CARP implementation is BSD-licensed and compatible with jonerix.
//! This crate ports its wire format and election rules and keeps the Linux
//! raw sockets and netlink calls apart from the protocol core.

pub mod config;
pub mod daemon;
pub mod dataplane;
pub mod iface;
pub mod io;
pub mod load_balance;
pub mod proto;
pub mod state;
