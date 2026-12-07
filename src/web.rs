//! `sevpn web`: the TUI's job (list, connect, watchdog) behind a small LAN-only web page, plus
//! on/off for the tinyproxy that shares this box's VPN with the LAN.
use crate::*;
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader},
    net::{IpAddr, TcpListener},
    sync::{Arc, Mutex},
};

const PAGE: &str = include_str!("web.html");
const TINYPROXY_CONF: &str = "/etc/tinyproxy/tinyproxy.conf";

#[derive(Default)]
struct State {
    rows: Vec<(Server, ServerInfo)>,
    loading: bool,
    total: usize,
    loaded: usize,
    conn: Option<(Conn, String, &'static str)>, // handle, host, protocol
    connecting: Option<String>,
    msg: String,
}

type S = Arc<Mutex<State>>;

pub fn serve(addr: &str) -> Result<(), Box<dyn Error>> {
    let st: S = Arc::default();
    refresh(&st);
    let wd = st.clone();
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(3));
        watchdog(&wd);
    });
    let listener = TcpListener::bind(addr)?;
    eprintln!("sevpn web: http://{addr}");
    for s in listener.incoming().flatten() {
        let st = st.clone();
        std::thread::spawn(move || drop(handle(s, &st)));
    }
    Ok(())
}

fn refresh(st: &S) {
    {
        let mut s = st.lock().unwrap();
        if s.loading {
            return;
        }
        (s.loading, s.total, s.loaded) = (true, 0, 0);
        s.rows.clear();
    }
    let st = st.clone();
    std::thread::spawn(move || {
        let servers = match fetch_api() {
            Ok((body, note)) => {
                if let Some(n) = note {
                    st.lock().unwrap().msg = n;
                }
                parse(&body)
            }
            Err(e) => {
                let mut s = st.lock().unwrap();
                (s.loading, s.msg) = (false, e.to_string());
                return;
            }
        };
        {
            let mut s = st.lock().unwrap();
            s.total = servers.len();
            s.loaded = servers.len();
            s.loading = false;
            s.rows = servers.into_iter().map(|srv| {
                let info = listed_info(&srv);
                (srv, info)
            }).collect();
            let _ = save_cache(&s.rows.iter().map(|(v, p)| (v.clone(), p.protos(v))).collect::<Vec<_>>());
        }
    });
}

fn connect_idx(st: &S, i: usize, want: Option<String>) -> Result<(), String> {
    if want.as_deref().is_some_and(|w| !["se", "ovpn-tcp", "ovpn-udp"].contains(&w)) {
        return Err("unknown protocol".into());
    }
    let (srv, protos, old) = {
        let mut s = st.lock().unwrap();
        if s.connecting.is_some() {
            return Err("already connecting".into());
        }
        let (srv, p) = s.rows.get(i).ok_or("no such server")?;
        let (srv, protos) = (srv.clone(), p.protos(srv));
        s.connecting = Some(srv.host.clone());
        (srv, protos, s.conn.take())
    };
    let st = st.clone();
    std::thread::spawn(move || {
        if let Some((c, _, _)) = old {
            disconnect(Some(c));
        }
        let r = connect(&srv, &protos, want.as_deref());
        let mut s = st.lock().unwrap();
        s.connecting = None;
        match r {
            Ok((c, p)) => {
                s.msg = format!("{} bağlandı ({p})", srv.host);
                s.conn = Some((c, srv.host, p));
            }
            Err(e) => s.msg = format!("{}: {e}", srv.host),
        }
    });
    Ok(())
}

/// Lowest ping first until one works: most listed servers still fail (login refused, no DHCP), and
/// trying them by hand costs a click and up to ~30 s each.
fn auto_connect(st: &S) -> Result<(), String> {
    let (order, old) = {
        let mut s = st.lock().unwrap();
        if s.connecting.is_some() {
            return Err("already connecting".into());
        }
        let mut order: Vec<(Server, String, u128)> = s.rows.iter().map(|(v, p)| (v.clone(), p.protos(v), p.ms)).collect();
        if order.is_empty() {
            return Err("no reachable servers".into());
        }
        order.sort_by_key(|o| o.2);
        s.connecting = Some(order[0].0.host.clone());
        (order, s.conn.take())
    };
    let st = st.clone();
    std::thread::spawn(move || {
        if let Some((c, _, _)) = old {
            disconnect(Some(c));
        }
        let n = order.len();
        let mut fails = vec![];
        for (k, (srv, protos, _)) in order.into_iter().enumerate() {
            st.lock().unwrap().connecting = Some(format!("{} ({}/{n})", srv.host, k + 1));
            match connect(&srv, &protos, None) {
                Ok((c, p)) => {
                    let mut s = st.lock().unwrap();
                    s.connecting = None;
                    s.msg = format!("{} bağlandı ({p}), {}. denemede", srv.host, k + 1);
                    s.conn = Some((c, srv.host, p));
                    return;
                }
                Err(e) => {
                    eprintln!("auto: {}: {e}", srv.host); // journalctl -u sevpn-web
                    fails.push(format!("{}: {e}", srv.host));
                }
            }
        }
        let mut s = st.lock().unwrap();
        s.connecting = None;
        s.msg = format!("{n} sunucunun hiçbirine bağlanılamadı — {}", fails.join(" · "));
    });
    Ok(())
}

/// Same job as the TUI's: a dead tunnel left in place keeps the default route and DNS pointing into
/// it, so the whole box (and every proxy client) looks offline.
fn watchdog(st: &S) {
    let (host, is_se) = {
        let mut s = st.lock().unwrap();
        match &mut s.conn {
            Some((Conn::Ovpn(child), h, _)) => {
                if matches!(child.try_wait(), Ok(None)) {
                    return;
                }
                (h.clone(), false)
            }
            Some((Conn::Se, h, _)) => (h.clone(), true),
            _ => return,
        }
    };
    if is_se && se_established() {
        return; // vpncmd is slow-ish: checked without holding the lock
    }
    let mut s = st.lock().unwrap();
    if s.conn.as_ref().is_some_and(|c| c.1 == host) {
        let (c, _, _) = s.conn.take().unwrap();
        s.msg = format!("{host}: tünel koptu, normal internete dönüldü");
        drop(s);
        disconnect(Some(c));
    }
}

fn proxy_state() -> Value {
    let conf = fs::read_to_string(TINYPROXY_CONF).unwrap_or_default();
    let active = Command::new("systemctl").args(["is-active", "tinyproxy"]).output().is_ok_and(|o| o.stdout.starts_with(b"active"));
    let port = conf.lines().find_map(|l| l.strip_prefix("Port ")).unwrap_or("").trim();
    let allow: Vec<&str> = conf.lines().filter_map(|l| l.strip_prefix("Allow ")).map(str::trim).collect();
    json!({ "installed": !conf.is_empty(), "active": active, "port": port, "allow": allow })
}

fn state_json(st: &S) -> Value {
    let s = st.lock().unwrap();
    let servers: Vec<Value> = s
        .rows
        .iter()
        .enumerate()
        .map(|(i, (v, p))| {
            json!({ "i": i, "cc": v.country, "host": v.host, "ip": v.ip, "ms": p.ms as u64,
                    "mbps": v.speed as f64 / 1e6, "score": v.score, "protos": p.protos(v) })
        })
        .collect();
    json!({
        "connected": s.conn.as_ref().map(|c| json!({ "host": c.1, "proto": c.2 })),
        "connecting": s.connecting, "msg": s.msg,
        "loading": s.loading, "loaded": s.loaded, "total": s.total,
        "servers": servers, "proxy": proxy_state(),
    })
}

fn reply(s: &mut TcpStream, status: &str, ctype: &str, body: &str) -> std::io::Result<()> {
    write!(s, "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}", body.len())
}

fn handle(mut s: TcpStream, st: &S) -> std::io::Result<()> {
    s.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut r = BufReader::new(s.try_clone()?);
    let mut line = String::new();
    r.read_line(&mut line)?;
    // Custom header => cross-site pages can't POST here without a CORS preflight we never answer.
    let mut ours = false;
    loop {
        let mut h = String::new();
        if r.read_line(&mut h)? <= 2 {
            break;
        }
        ours |= h.to_ascii_lowercase().starts_with("x-sevpn:");
    }
    // The page drives this box's routing: LAN only.
    let lan = s.peer_addr().is_ok_and(|a| match a.ip() {
        IpAddr::V4(v) => v.is_private() || v.is_loopback(),
        IpAddr::V6(v) => v.is_loopback(),
    });
    if !lan {
        return reply(&mut s, "403 Forbidden", "text/plain", "LAN only");
    }
    let mut parts = line.split_whitespace();
    let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or("/"));
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let q = |k: &str| query.split('&').find_map(|kv| kv.strip_prefix(k)?.strip_prefix('=')).map(str::to_owned);
    let json = |s: &mut TcpStream, v: Value| reply(s, "200 OK", "application/json", &v.to_string());
    let done = |s: &mut TcpStream, r: Result<(), String>| match r {
        Ok(()) => json(s, json!({ "ok": true })),
        Err(e) => reply(s, "400 Bad Request", "application/json", &json!({ "error": e }).to_string()),
    };
    if method == "POST" && !ours {
        return reply(&mut s, "403 Forbidden", "text/plain", "missing X-Sevpn header");
    }
    match (method, path) {
        ("GET", "/") => reply(&mut s, "200 OK", "text/html; charset=utf-8", PAGE),
        ("GET", "/api/state") => json(&mut s, state_json(st)),
        // Through the default route, i.e. the VPN when connected.
        ("GET", "/api/exit") => {
            let v = match https_get("ipinfo.io", "/country") {
                Ok(c) => json!({ "country": c.trim() }),
                Err(e) => json!({ "error": e }),
            };
            json(&mut s, v)
        }
        ("POST", "/api/refresh") => {
            refresh(st);
            done(&mut s, Ok(()))
        }
        ("POST", "/api/connect") => {
            let r = q("i").and_then(|i| i.parse().ok()).ok_or("bad index".to_string());
            let r = r.and_then(|i| connect_idx(st, i, q("p").filter(|p| p != "auto")));
            done(&mut s, r)
        }
        ("POST", "/api/auto") => done(&mut s, auto_connect(st)),
        ("POST", "/api/disconnect") => {
            let c = st.lock().unwrap().conn.take();
            match c {
                Some((c, host, _)) => {
                    disconnect(Some(c));
                    st.lock().unwrap().msg = format!("{host} bağlantısı kesildi");
                    done(&mut s, Ok(()))
                }
                None => done(&mut s, Err("not connected".into())),
            }
        }
        ("POST", "/api/proxy") => {
            let on = q("on").as_deref() == Some("1");
            done(&mut s, run(Command::new("systemctl").args([if on { "start" } else { "stop" }, "tinyproxy"])))
        }
        _ => reply(&mut s, "404 Not Found", "text/plain", "not found"),
    }
}
