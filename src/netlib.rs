//! `std.net` as the compiler sees it: its types, routines and methods.
//! The C side is runtime/net.inc.

use crate::ast::{CapKind, Handle, StdFn, Type};

/// Struct types added to a program that imports `std.net`.
pub const PRELUDE: &str = r#"
type net.Addr {
    str ip
    i64 port
}
type net.Packet {
    net.Addr from
    []u8 data
}
type net.Header {
    str name
    str value
}
type net.Request {
    str url
    str method = "GET"
    []net.Header headers = []
    []u8 body = []
    duration timeout = 30s
    duration connect_timeout = 10s
    i64 max_bytes = 16777216
    i64 max_redirects = 0
    bool insecure = false
}
type net.Timing {
    duration dns
    duration connect
    duration tls
    duration first_byte
    duration total
}
type net.Reply {
    str ip
    bool reached
    i64 ttl
    duration time
}
type net.IfAddr {
    str ip
    i64 prefix
}
type net.Interface {
    str name
    bool up
    bool loopback
    i64 mtu
    str mac
    []net.IfAddr addrs
}
type net.Response {
    i64 status
    str version
    []net.Header headers
    []u8 body
    str url
    net.Addr remote
    net.Timing timing
}
"#;

pub fn bytes() -> Type {
    Type::List(Box::new(Type::U8))
}

fn named(n: &str) -> Type {
    Type::Named(format!("net.{n}"))
}

fn fails(t: Type) -> Type {
    Type::maybe(t, true, false)
}

/// Which capability a call needs, and which arguments name the target.
#[derive(Clone, Copy, PartialEq)]
pub enum Need {
    Nothing,
    /// Arguments (i, i + 1) are host and port.
    HostPort(CapKind, usize),
    /// Argument 0 is a host; any allowed port will do (DNS).
    Host,
    /// Any `net` capability (facts about this machine's network).
    Any,
    /// Argument 0 is a `net.Request`.
    Request,
}

pub struct Op {
    pub f: StdFn,
    pub params: Vec<Type>,
    pub ret: Type,
    pub need: Need,
}

fn op(name: &'static str, params: Vec<Type>, ret: Type, need: Need) -> Option<Op> {
    Some(Op { f: StdFn::Rt { name, caps: need != Need::Nothing }, params, ret, need })
}

/// `net.<name>(...)`
pub fn routine(name: &str) -> Option<Op> {
    use Type::{Duration, I64, Str};
    let conn = || fails(Type::Handle(Handle::Conn));
    let dial = || vec![Str, I64, Duration];
    let out = Need::HostPort(CapKind::Net, 0);
    let bind = Need::HostPort(CapKind::NetListen, 0);
    match name {
        "lookup" => op("rt_net_lookup", vec![Str], fails(Type::List(Box::new(Str))), Need::Host),
        "ping" => op("rt_net_ping", vec![Str, Duration], fails(named("Reply")), Need::Host),
        "probe" => {
            let reply = Type::maybe(named("Reply"), true, true);
            op("rt_net_probe", vec![Str, I64, I64, Duration], reply, Need::Host)
        }
        "interfaces" => op("rt_net_interfaces", vec![], fails(Type::List(Box::new(named("Interface")))), Need::Any),
        "reverse" => op("rt_net_reverse", vec![Str], fails(Str), Need::Host),
        "dial" => op("rt_net_dial", dial(), conn(), out),
        "dial_tls" => op("rt_net_dial_tls", dial(), conn(), out),
        "dial_udp" => op("rt_net_dial_udp", dial(), conn(), out),
        "listen" => op("rt_net_listen", vec![Str, I64], fails(Type::Handle(Handle::Listener)), bind),
        "listen_udp" => op("rt_net_listen_udp", vec![Str, I64], fails(Type::Handle(Handle::Udp)), bind),
        "request" => op("rt_net_request", vec![named("Request")], fails(named("Response")), Need::Request),
        _ => None,
    }
}

/// Built-in methods on sockets, bytes, strings, headers and durations.
/// `params` leaves out the receiver.
pub fn method(recv: &Type, name: &str) -> Option<Op> {
    use Type::{Bool, Duration, I64, Str, Void};
    let none = Need::Nothing;
    let done = || fails(Void);
    let addr = || fails(named("Addr"));
    match (recv, name) {
        (Type::Handle(_), "close") => op("rt_sock_close", vec![], Void, none),
        (Type::Handle(_), "local") => op("rt_sock_local", vec![], addr(), none),
        (Type::Handle(Handle::Conn), _) => match name {
            "read" => op("rt_conn_read", vec![I64, Duration], Type::maybe(bytes(), true, true), none),
            "read_exact" => op("rt_conn_read_exact", vec![I64, Duration], fails(bytes()), none),
            "read_until" => op("rt_conn_read_until", vec![Str, I64, Duration], Type::maybe(bytes(), true, true), none),
            "write" => op("rt_conn_write", vec![bytes(), Duration], done(), none),
            "finish" => op("rt_conn_finish", vec![], done(), none),
            "peer" => op("rt_conn_peer", vec![], addr(), none),
            "nodelay" => op("rt_conn_nodelay", vec![Bool], done(), none),
            "keepalive" => op("rt_conn_keepalive", vec![Bool], done(), none),
            "ttl" => op("rt_sock_ttl", vec![I64], done(), none),
            _ => None,
        },
        (Type::Handle(Handle::Listener), "accept") => {
            op("rt_listener_accept", vec![], fails(Type::Handle(Handle::Conn)), none)
        }
        (Type::Handle(Handle::Udp), _) => match name {
            "send" => op("rt_udp_send", vec![Str, I64, bytes()], done(), Need::HostPort(CapKind::Net, 0)),
            "recv" => op("rt_udp_recv", vec![I64, Duration], fails(named("Packet")), none),
            "broadcast" => op("rt_udp_broadcast", vec![Bool], done(), none),
            "ttl" => op("rt_sock_ttl", vec![I64], done(), none),
            _ => None,
        },
        (Str, "bytes") => op("rt_str_bytes", vec![], bytes(), none),
        (Type::List(el), _) if **el == Type::U8 => match name {
            "text" => op("rt_bytes_text", vec![], fails(Str), none),
            "hex" => op("rt_bytes_hex", vec![], Str, none),
            _ => None,
        },
        (Type::List(el), "get") if **el == named("Header") => {
            op("rt_headers_get", vec![Str], Type::maybe(Str, false, true), none)
        }
        (Type::F64, "round") => op("rt_f64_round", vec![], Type::F64, none),
        (Type::F64, "floor") => op("rt_f64_floor", vec![], Type::F64, none),
        (Type::F64, "ceil") => op("rt_f64_ceil", vec![], Type::F64, none),
        (Type::F64, "abs") => op("rt_f64_abs", vec![], Type::F64, none),
        (Type::F64, "sqrt") => op("rt_f64_sqrt", vec![], Type::F64, none),
        (Type::F64, "fixed") => op("rt_f64_fixed", vec![I64], Str, none),
        (Duration, "ms") => op("rt_duration_ms", vec![], I64, none),
        (Duration, "us") => op("rt_duration_us", vec![], I64, none),
        _ => None,
    }
}
