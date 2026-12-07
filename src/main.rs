mod gui;
mod tui;
mod web;

use std::{
    env, error::Error, fs,
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

const VPN_NAME: &str = "sevpn";

#[cfg(windows)]
mod os {
    pub const OPENVPN: &[&str] = &[r"C:\Program Files\OpenVPN\bin\openvpn.exe"];
    pub const VPNCMD: &[&str] = &[r"C:\Program Files\SoftEther VPN Client\vpncmd_x64.exe", r"C:\Program Files\SoftEther VPN Client\vpncmd.exe"];
    pub const CONNECTOR: &[&str] = &[r"C:\Program Files\OpenVPN Connect\ovpnconnector.exe"];
    pub const ADMIN: &str = "run as Administrator?";
    pub const INSTALL: &str = "install SoftEther VPN Client or OpenVPN";
}

#[cfg(not(windows))]
mod os {
    pub const OPENVPN: &[&str] = &["/usr/sbin/openvpn", "/usr/bin/openvpn"];
    pub const VPNCMD: &[&str] = &["/usr/bin/vpncmd"];
    pub const CONNECTOR: &[&str] = &[];
    pub const ADMIN: &str = "run with sudo?";
    pub const INSTALL: &str = "sudo apt install softether-vpnclient softether-vpncmd openvpn";
}

/// SoftEther on Linux only brings up the tap device; address, routes and DNS are ours to set
/// (the Windows client does all of this itself).
#[cfg(not(windows))]
mod linux_net {
    use std::process::Command;

    pub const DEV: &str = "vpn_vpn"; // SoftEther names the tap "vpn_" + lowercased NIC name
    const PROTO: &str = "99"; // tags our host route so `down` can flush it without remembering the IP

    fn ip_route(args: &[&str]) -> String {
        Command::new("ip").arg("route").args(args).output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default()
    }

    fn after<'a>(line: &'a str, key: &str) -> Option<&'a str> {
        let w: Vec<&str> = line.split_whitespace().collect();
        w.iter().position(|x| *x == key).and_then(|i| w.get(i + 1)).copied()
    }

    pub fn up(server_ip: &str) -> Result<(), String> {
        // Pin the tunnel's own TCP session to the physical link, or moving the default route into the
        // VPN would send the tunnel through itself.
        let def = ip_route(&["show", "default"]);
        let line = def.lines().find(|l| !l.contains(DEV)).ok_or("no default route")?;
        let (gw, dev) = (after(line, "via").ok_or("no gateway")?, after(line, "dev").ok_or("no device")?);
        crate::run(Command::new("ip").args(["route", "replace", &format!("{server_ip}/32"), "via", gw, "dev", dev, "proto", PROTO]))?;
        // SoftEther leaves the tap down. MTU 1200: at 1500 the outer UDP-acceleration packet exceeds the
        // path MTU and fragments (loss, latency spikes); 1200 is what the openworld app measured best here.
        crate::run(Command::new("ip").args(["link", "set", DEV, "mtu", "1200", "up"]))?;
        // Metric 50 beats the Wi-Fi/Ethernet default (100-600) without deleting it, so the LAN and SSH
        // keep working. -C resolv.conf: don't let dhcpcd overwrite systemd-resolved's symlink.
        // -L: no 169.254 fallback. -A: skip the ARP conflict probe (seconds per connect; the
        // SecureNAT subnet is the server's own, nothing else answers there).
        crate::run(Command::new("dhcpcd").args(["-4", "-L", "-A", "-w", "-t", "15", "-m", "50", "-C", "resolv.conf", DEV]))?;
        // VPN Gate's SecureNAT gateway also answers DNS; send every lookup there to skip the ISP's
        // poisoned resolver.
        let vgw = ip_route(&["show", "default", "dev", DEV]).lines().find_map(|l| after(l, "via").map(str::to_owned)).ok_or("VPN gave no gateway")?;
        crate::run(Command::new("resolvectl").args(["dns", DEV, &vgw]))?;
        crate::run(Command::new("resolvectl").args(["domain", DEV, "~."]))?;
        Ok(())
    }

    pub fn down() {
        // -4 must match `up`: dhcpcd picks its control socket by protocol, a bare -x misses the
        // daemon and a stale one then swallows the next `up` (returns at once, no lease).
        let _ = Command::new("dhcpcd").args(["-4", "-x", DEV]).output();
        let _ = Command::new("resolvectl").args(["revert", DEV]).output();
        let _ = Command::new("ip").args(["route", "flush", "proto", PROTO]).output();
    }

    /// Ubuntu's SoftEther 5.x client service stops passing traffic through the tap once its first
    /// session has ended: the next session establishes, but DHCP never gets an answer until the
    /// service restarts (which is all a reboot did). Restart it and wait until vpncmd reaches it again.
    pub fn restart_client(vpncmd: &str) {
        let _ = Command::new("systemctl").args(["restart", "softether-vpnclient"]).output();
        let t0 = std::time::Instant::now();
        while t0.elapsed() < std::time::Duration::from_secs(10) {
            if crate::run(Command::new(vpncmd).args(["localhost", "/CLIENT", "/CMD", "AccountList"])).is_ok() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
    }

    /// OpenVPN children outlive us when the window closes mid-connect; one left retrying in the
    /// background fights every later tunnel until reboot.
    pub fn kill_stray_openvpn() {
        let _ = Command::new("pkill").args(["-f", "openvpn --config .*/sevpn-.*\\.ovpn"]).output();
    }
}

#[derive(Clone)]
struct Server {
    host: String,
    ip: String,
    country: String,
    score: u64,
    speed: u64,
    ping_ms: u64,
    tcp: u16, // SoftEther serves SE-VPN and OpenVPN-TCP on the same TCP listener
    udp: u16, // 0 = no OpenVPN-UDP
}

#[derive(Default)]
struct ServerInfo {
    ms: u128,
    se: bool,
    ovpn_tcp: bool,
    ovpn_udp: bool,
}

impl ServerInfo {
    fn protos(&self, s: &Server) -> String {
        let mut v = vec![];
        if self.se { v.push("SE-VPN".to_string()) }
        if self.ovpn_tcp { v.push(format!("OVPN-TCP:{}", s.tcp)) }
        if self.ovpn_udp { v.push(format!("OVPN-UDP:{}", s.udp)) }
        v.join(" ")
    }
}

// ---------- API ----------

/// Next to the binary: survives reboots (Ubuntu wipes /tmp) and is the same with or without sudo
/// (HOME isn't). Installed from the .deb the binary sits in /usr/bin, so use the world-writable
/// cache dir the package's postinst creates instead.
fn data_dir() -> PathBuf {
    let cache = Path::new("/var/cache/sevpn");
    let exe = env::current_exe().ok();
    if exe.as_deref().is_some_and(|e| e.starts_with("/usr")) && cache.is_dir() {
        return cache.to_path_buf();
    }
    exe.and_then(|p| p.parent().map(Path::to_path_buf)).unwrap_or_else(env::temp_dir)
}

/// Body, plus a note when it came from the cache (the caller decides how to show it: the TUI owns the screen).
fn fetch_api() -> Result<(String, Option<String>), Box<dyn Error>> {
    // Firestore can still be slow or down: fall back to the last good list.
    let cache = data_dir().join("sevpn-list-v2.tsv");
    match fetch_list() {
        Ok(body) if body.starts_with("v2") => {
            let _ = fs::write(&cache, &body);
            Ok((body, None))
        }
        r => {
            let why = r.err().unwrap_or_else(|| "bad body".into());
            let body = fs::read_to_string(&cache)
                .map_err(|_| format!("list unreachable ({why}) and no cached list: copy sevpn-list-v2.tsv to {}", data_dir().display()))?;
            Ok((body, Some(format!("list unreachable ({why}), using cached list"))))
        }
    }
}

// Same source as the openworld app: its GitHub Action mirrors the VPN Gate API into this Firestore
// collection every 30 min, because vpngate.net (and GitHub) are blocked on this network while Google
// isn't. The collection is world-readable; the key is the app's public client key.
const FIRESTORE_HOST: &str = "firestore.googleapis.com";
const FIRESTORE_DOC: &str = "/v1/projects/openworld-vpn-7f3b1/databases/(default)/documents/vpngate_list_v2/list";
const OVPN_DOC: &str = "/v1/projects/openworld-vpn-7f3b1/databases/(default)/documents/vpngate_list_v2/ovpn";
const FIREBASE_KEY: &str = "AIzaSyDh6DjBtd6R7U0UnKki1knlRzGYaxkktJw";

fn https_get(host: &str, path: &str) -> Result<String, String> {
    use std::net::ToSocketAddrs;
    let e = |x: &dyn std::fmt::Display| x.to_string();
    let addrs: Vec<SocketAddr> = (host, 443).to_socket_addrs().map_err(|x| e(&x))?.collect();
    // The router hands out an IPv6 route that goes nowhere: try IPv4 first.
    let addr = addrs.iter().find(|a| a.is_ipv4()).or(addrs.first()).ok_or("DNS failed")?;
    let tcp = TcpStream::connect_timeout(addr, Duration::from_secs(10)).map_err(|x| e(&x))?;
    tcp.set_read_timeout(Some(Duration::from_secs(30))).map_err(|x| e(&x))?; // per read, not per body
    let mut s = native_tls::TlsConnector::new().map_err(|x| e(&x))?.connect(host, tcp).map_err(|x| e(&x))?;
    // HTTP/1.0 => no chunked encoding.
    s.write_all(format!("GET {path} HTTP/1.0\r\nHost: {host}\r\nConnection: close\r\n\r\n").as_bytes()).map_err(|x| e(&x))?;
    // Stop at Content-Length: Google doesn't always close right away, and waiting for EOF cost a full
    // read timeout per document. Without the header, read to close; a cut-off body fails the JSON parse.
    // A read error mid-body (timeout, reset) must not pass for EOF: the truncated JSON would only
    // surface later as a confusing "EOF while parsing".
    let mut buf = vec![];
    let mut chunk = [0u8; 16384];
    let mut want: Option<usize> = None; // header + body length, once Content-Length is known
    loop {
        let n = match s.read(&mut chunk) {
            Ok(n) => n,
            // Some servers drop TLS without close_notify after the full body: fine if it's all here.
            Err(_) if want.is_some_and(|w| buf.len() >= w) => 0,
            Err(x) => return Err(format!("read failed after {} bytes: {x}", buf.len())),
        };
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if want.is_none() {
            if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&buf[..end]).to_ascii_lowercase();
                want = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .and_then(|v| v.trim().parse::<usize>().ok())
                    .map(|len| end + 4 + len);
            }
        }
        if want.is_some_and(|w| buf.len() >= w) {
            break;
        }
    }
    if let Some(w) = want.filter(|&w| buf.len() < w) {
        return Err(format!("truncated response: {} of {w} bytes", buf.len()));
    }
    let text = String::from_utf8_lossy(&buf);
    let (head, body) = text.split_once("\r\n\r\n").ok_or("bad HTTP response")?;
    let status = head.lines().next().unwrap_or_default();
    if !status.contains(" 200") {
        return Err(status.to_string());
    }
    Ok(body.to_string())
}

/// The whole list in one document: ip, port, cc, country, speed, sessions, uptime, proto, score,
/// ping, host — tab separated, one server per line, first line "v2". ~6 KB, so no chunking and no
/// half-written list while the Action rewrites it. The old chunked full-CSV collection is gone.
fn fetch_list() -> Result<String, String> {
    let body = https_get(FIRESTORE_HOST, &format!("{FIRESTORE_DOC}?key={FIREBASE_KEY}")).map_err(|e| format!("list: {e}"))?;
    let doc: serde_json::Value = serde_json::from_str(&body).map_err(|e| format!("list: {e}"))?;
    doc["fields"]["data"]["stringValue"].as_str().map(str::to_owned).ok_or_else(|| "list: no data".to_string())
}

fn parse(body: &str) -> Vec<Server> {
    let mut lines = body.lines().filter(|l| !l.trim().is_empty());
    if lines.next().map(str::trim) != Some("v2") {
        return vec![]; // unknown format: caller falls back to the cached list
    }
    lines
        .filter_map(|line| {
            let f: Vec<&str> = line.split('\t').collect();
            if f.len() < 7 {
                return None;
            }
            let num = |i: usize| f.get(i).and_then(|v| v.trim().parse::<u64>().ok());
            let port: u16 = f.get(1).and_then(|v| v.trim().parse().ok())?;
            let udp = f.get(7).map(|p| p.eq_ignore_ascii_case("udp")).unwrap_or(false);
            Some(Server {
                // SoftEther multiplexes SE-VPN and OpenVPN-TCP on one TCP listener; when the
                // published config is UDP the TCP port is unknown, so fall back to 443 like before.
                host: f.get(10).map(|h| h.trim().to_string()).filter(|h| !h.is_empty()).unwrap_or_else(|| f[0].trim().to_string()),
                ip: f[0].trim().into(),
                country: f[2].trim().into(),
                score: num(8).unwrap_or(0),
                speed: num(4).unwrap_or(0),
                ping_ms: num(9).unwrap_or(0),
                tcp: if udp { 443 } else { port },
                udp: if udp { port } else { 0 },
            })
        })
        .collect()
}

fn listed_info(s: &Server) -> ServerInfo {
    ServerInfo {
        ms: s.ping_ms as u128,
        se: true,
        ovpn_tcp: s.udp == 0,
        ovpn_udp: s.udp > 0,
    }
}

/// Real liveness check, as in the openworld app. A TCP connect proves nothing here (the network
/// fakes SYN-ACKs) and the list goes stale within hours, so only an HTTP answer from the server's
/// TLS listener counts. No SNI: the censor drops ClientHellos that name a host. Returns the time
/// to that answer, which is also the real latency from this network (the list's ping isn't).
fn probe(ip: &str, port: u16) -> Option<Duration> {
    let t0 = Instant::now();
    let addr: SocketAddr = format!("{ip}:{port}").parse().ok()?;
    let tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(6)).ok()?;
    tcp.set_read_timeout(Some(Duration::from_secs(8))).ok()?;
    tcp.set_write_timeout(Some(Duration::from_secs(8))).ok()?;
    let tls = native_tls::TlsConnector::builder()
        .use_sni(false)
        .danger_accept_invalid_certs(true) // cert is for opengw.net, we dial the IP
        .danger_accept_invalid_hostnames(true)
        .build()
        .ok()?;
    let mut s = tls.connect(ip, tcp).ok()?;
    s.write_all(format!("GET / HTTP/1.0\r\nHost: {ip}\r\n\r\n").as_bytes()).ok()?;
    let mut buf = [0u8; 8];
    let n = s.read(&mut buf).ok()?;
    buf[..n].starts_with(b"HTTP/").then(|| t0.elapsed())
}

// ---------- cache (so `connect N` matches the last `list`) ----------

fn cache_path() -> PathBuf {
    data_dir().join("sevpn-list.txt")
}

fn save_cache(rows: &[(Server, String)]) -> std::io::Result<()> {
    // No field contains commas (host, ip, cc, digits, base64, space-separated protos).
    let text: String = rows
        .iter()
        .map(|(s, p)| format!("{},{},{},{},{},{}\n", s.host, s.ip, s.country, s.tcp, s.udp, p))
        .collect();
    fs::write(cache_path(), text)
}

fn load_cache() -> Result<Vec<(Server, String)>, Box<dyn Error>> {
    let text = fs::read_to_string(cache_path()).map_err(|_| "run `sevpn list` first")?;
    Ok(text
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split(',').collect();
            (f.len() == 6).then(|| {
                (
                    Server {
                        host: f[0].into(),
                        ip: f[1].into(),
                        country: f[2].into(),
                        tcp: f[3].parse().unwrap_or(443),
                        udp: f[4].parse().unwrap_or(0),
                        ping_ms: 0,
                        score: 0,
                        speed: 0,
                    },
                    f[5].to_string(),
                )
            })
        })
        .collect())
}

// ---------- connect ----------

/// Live connection handle; OpenVPN runs as a child process we own.
enum Conn {
    Se,
    Ovpn(Child),
    Connector, // OpenVPN Connect's ovpnconnector service
}

type ConnResult = Result<(Conn, &'static str), String>;

/// Runs quietly (the TUI owns the screen) and surfaces the tool's last output line on failure.
fn run(cmd: &mut Command) -> Result<(), String> {
    let o = cmd.output().map_err(|e| format!("{:?}: {e}", cmd.get_program()))?;
    if o.status.success() {
        return Ok(());
    }
    let out = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    Err(out.lines().map(str::trim).filter(|l| !l.is_empty()).last().unwrap_or("failed").to_string())
}

fn first_existing(paths: &[&str]) -> Option<String> {
    paths.iter().find(|p| Path::new(p).exists()).map(|p| p.to_string())
}

fn connect_se(s: &Server, vpncmd: &str) -> Result<Conn, String> {
    // SoftEther VPN Client (same engine as the official VPN Gate client). VPN Gate hub = "VPNGATE", anonymous auth.
    let cmd = |args: &str| run(Command::new(vpncmd).args(["localhost", "/CLIENT", "/CMD"]).args(args.split(' ')));
    #[cfg(not(windows))]
    {
        linux_net::down(); // leftovers from a previous server
        linux_net::restart_client(vpncmd);
    }
    let _ = cmd("NicCreate VPN");
    let _ = cmd("NicEnable VPN"); // an existing adapter may have been disabled (e.g. by the VPN Gate client)
    let _ = cmd(&format!("AccountDisconnect {VPN_NAME}"));
    let _ = cmd(&format!("AccountDelete {VPN_NAME}"));
    cmd(&format!("AccountCreate {VPN_NAME} /SERVER:{}:{} /HUB:VPNGATE /USERNAME:vpn /NICNAME:VPN", s.ip, s.tcp))?;
    cmd(&format!("AccountConnect {VPN_NAME}"))?;
    // AccountConnect only starts dialing. Wait for the session, otherwise the UI says "connected" while
    // the handshake is still running and the next click cancels it.
    // Healthy VPN Gate handshakes finish in 2-6 s (openworld measured 6.2 s worst); a dead server
    // would otherwise hold the user for 40 s.
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(15) {
        std::thread::sleep(Duration::from_millis(500));
        let st = se_status();
        if st.contains("Session Established") {
            #[cfg(not(windows))]
            if let Err(e) = linux_net::up(&s.ip) {
                linux_net::down();
                let _ = cmd(&format!("AccountDisconnect {VPN_NAME}"));
                let hint = if e.contains("not permitted") { format!(" ({})", os::ADMIN) } else { String::new() };
                return Err(format!("tunnel up but network setup failed: {e}{hint}"));
            }
            return Ok(Conn::Se);
        }
        // SoftEther only says "Retrying" after the first attempt failed; don't sit out the 15 s.
        if st.contains("Retrying") {
            break;
        }
    }
    let _ = cmd(&format!("AccountDisconnect {VPN_NAME}"));
    Err("SE-VPN: server did not accept the session".into())
}

/// Only the "Session Status" line counts: every status dump, even of a server that never answered,
/// carries "First Session has been Established since|-" and "Number of Established Sessions|0",
/// so a bare contains("Established") said "up" from the first poll on.
fn se_established() -> bool {
    se_status().contains("Session Established")
}

/// The "Session Status" value, empty when vpncmd fails.
fn se_status() -> String {
    vpncmd_bin()
        .and_then(|v| {
            Command::new(v).args(["localhost", "/CLIENT", "/CMD", "AccountStatusGet", VPN_NAME]).stdin(Stdio::null()).output().ok()
        })
        .and_then(|o| {
            String::from_utf8_lossy(&o.stdout).lines().find(|l| l.starts_with("Session Status")).map(|l| l.rsplit('|').next().unwrap_or("").trim().to_string())
        })
        .unwrap_or_default()
}

/// One OpenVPN template serves every server: VPN Gate's configs are byte-identical apart from the
/// `remote` line (the CA and client cert are shared), so the Action publishes the template once
/// next to the list instead of shipping a 1.3 MB CSV of near-duplicates.
fn ovpn_template() -> Result<String, String> {
    let cache = data_dir().join("sevpn-ovpn.conf");
    let fresh = https_get(FIRESTORE_HOST, &format!("{OVPN_DOC}?key={FIREBASE_KEY}"))
        .and_then(|b| serde_json::from_str::<serde_json::Value>(&b).map_err(|e| e.to_string()))
        .and_then(|d| d["fields"]["data"]["stringValue"].as_str().map(str::to_owned).ok_or_else(|| "no data".into()))
        .ok()
        .filter(|t| t.contains("<ca>"));
    if let Some(t) = fresh {
        let _ = fs::write(&cache, &t);
        return Ok(t);
    }
    fs::read_to_string(&cache).map_err(|_| "OpenVPN template unreachable and not cached".to_string())
}

fn write_ovpn_cfg(s: &Server, udp: bool) -> Result<PathBuf, String> {
    let cfg_path = env::temp_dir().join(format!("sevpn-{}.ovpn", s.host));
    let tpl = ovpn_template()?;
    let cfg = format!(
        "{}\nproto {}\nremote {} {}\n",
        tpl.trim_end(),
        if udp { "udp" } else { "tcp" },
        s.ip,
        if udp { s.udp } else { s.tcp },
    );
    fs::write(&cfg_path, cfg).map_err(|e| e.to_string())?;
    Ok(cfg_path)
}

fn connect_ovpn(s: &Server, bin: &str, udp: bool) -> Result<Conn, String> {
    let cfg_path = write_ovpn_cfg(s, udp)?;
    let log_path = env::temp_dir().join("sevpn-openvpn.log");
    let _ = fs::remove_file(&log_path);
    // VPN Gate still uses AES-128-CBC, which OpenVPN 2.6+ no longer negotiates by default.
    let mut cmd = Command::new(bin);
    cmd.arg("--config").arg(&cfg_path)
        .arg("--log").arg(&log_path)
        .args(["--data-ciphers", "AES-256-GCM:AES-128-GCM:AES-128-CBC"])
        // VPN Gate certs are SHA-1/short keys that OpenSSL 3's default security level rejects
        // ("ca md too weak"), which fails every handshake on current Ubuntu.
        .args(["--tls-cipher", "DEFAULT:@SECLEVEL=0"]);
    // Linux OpenVPN ignores pushed DNS on its own; Ubuntu's openvpn package ships this hook.
    let dns_hook = "/etc/openvpn/update-resolv-conf";
    if !cfg!(windows) && Path::new(dns_hook).exists() {
        cmd.args(["--script-security", "2", "--up", dns_hook, "--down", dns_hook]);
    }
    let mut child = cmd
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(30) {
        std::thread::sleep(Duration::from_millis(300));
        let log = fs::read_to_string(&log_path).unwrap_or_default();
        if log.contains("Initialization Sequence Completed") {
            return Ok(Conn::Ovpn(child));
        }
        if let Ok(Some(_)) = child.try_wait() {
            let last = log.lines().filter(|l| !l.trim().is_empty()).last().unwrap_or("openvpn exited");
            return Err(format!("{last} ({})", os::ADMIN));
        }
    }
    let _ = child.kill();
    Err(format!("OpenVPN timed out, see {}", log_path.display()))
}

fn connect_connector(s: &Server, bin: &str, udp: bool) -> Result<Conn, String> {
    // OpenVPN Connect (3.x) has no foreground CLI: its connector runs a service that dials a profile file.
    let cfg_path = write_ovpn_cfg(s, udp)?;
    let log_path = env::temp_dir().join("sevpn-connector.log");
    let _ = fs::remove_file(&log_path);
    // ovpnconnector exits 0 even on "Access Denied", so judge by its output too.
    let c = |args: &[&str]| -> Result<String, String> {
        let o = Command::new(bin).args(args).output().map_err(|e| e.to_string())?;
        let out = String::from_utf8_lossy(&o.stdout).to_string() + &String::from_utf8_lossy(&o.stderr);
        let low = out.to_lowercase();
        if o.status.success() && !low.contains("denied") && !low.contains("error") { Ok(out.trim().to_string()) } else { Err(out.trim().to_string()) }
    };
    let _ = c(&["stop"]);
    let _ = c(&["install"]); // fails harmlessly when the service already exists
    let admin = |e: String| format!("{e} (run sevpn as Administrator)");
    c(&["set-config", "profile", &cfg_path.to_string_lossy()]).map_err(admin)?;
    c(&["set-config", "log", &log_path.to_string_lossy()]).map_err(admin)?;
    let started = c(&["start"]).map_err(admin)?;
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(30) {
        std::thread::sleep(Duration::from_millis(500));
        let log = fs::read_to_string(&log_path).unwrap_or_default();
        if log.lines().any(|l| l.contains("CONNECTED") && !l.contains("DISCONNECTED")) {
            return Ok(Conn::Connector);
        }
        if let Some(l) = log.lines().find(|l| ["AUTH_FAILED", "DISCONNECTED", "CONNECTION_TIMEOUT", "TLS_ERROR"].iter().any(|k| l.contains(k))) {
            let _ = c(&["stop"]);
            return Err(l.trim().to_string());
        }
    }
    let _ = c(&["stop"]);
    Err(format!("OpenVPN Connect did not connect. start said: '{}'", started.replace('\n', " ")))
}

fn vpncmd_bin() -> Option<String> {
    first_existing(os::VPNCMD)
}

fn openvpn_bin() -> Option<String> {
    first_existing(os::OPENVPN)
}

fn connector_bin() -> Option<String> {
    first_existing(os::CONNECTOR)
}

fn ovpn_available() -> bool {
    openvpn_bin().is_some() || connector_bin().is_some()
}

/// `want`: None = auto (SE-VPN if SoftEther client > OpenVPN if installed).
fn connect(s: &Server, protos: &str, want: Option<&str>) -> ConnResult {
    let has = |p: &str| protos.split(' ').any(|x| x.starts_with(p));
    // Fail before dialing: the SoftEther service would bring the tunnel up as root anyway, and we'd
    // only hit the permission error on the routes 10-40 s later.
    #[cfg(not(windows))]
    if !Command::new("id").arg("-u").output().is_ok_and(|o| o.stdout.starts_with(b"0\n")) {
        return Err("routes and DNS need root: run with sudo".into());
    }
    #[cfg(not(windows))]
    linux_net::kill_stray_openvpn();
    // Auto falls through to the next transport on failure: Ubuntu's SoftEther 5.01 client can't
    // handshake with many VPN Gate servers that OpenVPN (and the Windows client) reach fine.
    let mut errs: Vec<String> = vec![];
    for p in ["se", "ovpn-tcp", "ovpn-udp"].into_iter().filter(|p| want.is_none_or(|w| w == *p)) {
        let r = match p {
            "se" if has("SE-VPN") => vpncmd_bin().map(|v| connect_se(s, &v).map(|c| (c, "SE-VPN"))),
            "ovpn-tcp" | "ovpn-udp" if has(&p.to_uppercase()) => {
                let udp = p == "ovpn-udp";
                let name = if udp { "OpenVPN-UDP" } else { "OpenVPN-TCP" };
                openvpn_bin()
                    .map(|b| connect_ovpn(s, &b, udp))
                    .or_else(|| connector_bin().map(|b| connect_connector(s, &b, udp)))
                    .map(|r| r.map(|c| (c, name)))
            }
            _ => None,
        };
        match r {
            Some(Ok(c)) => return Ok(c),
            Some(Err(e)) => errs.push(e),
            None => {}
        }
    }
    if !errs.is_empty() {
        return Err(errs.join(" | "));
    }
    let need = if has("OVPN") && !ovpn_available() { "OpenVPN is not installed" } else { os::INSTALL };
    Err(format!("{protos}: {need}"))
}

fn disconnect(conn: Option<Conn>) {
    match conn {
        Some(Conn::Ovpn(mut c)) => {
            let _ = c.kill();
            let _ = c.wait();
        }
        Some(Conn::Connector) => {
            if let Some(b) = connector_bin() {
                let _ = Command::new(b).arg("stop").output();
            }
        }
        // Unknown state (CLI) or SE-VPN.
        _ => {
            #[cfg(not(windows))]
            {
                linux_net::down();
                linux_net::kill_stray_openvpn();
            }
            if let Some(v) = vpncmd_bin() {
                let _ = Command::new(v).args(["localhost", "/CLIENT", "/CMD", "AccountDisconnect", VPN_NAME]).output();
            }
        }
    }
}

// ---------- main ----------

fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).map(String::as_str)
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None => gui::run()?,
        Some("gui") => gui::run()?,
        Some("tui") => tui::run()?,
        Some("list") => {
            let (body, note) = fetch_api()?;
            if let Some(n) = note {
                eprintln!("{n}");
            }
            let mut servers = parse(&body);
            if let Some(c) = flag(&args, "-c") {
                servers.retain(|s| s.country.eq_ignore_ascii_case(c));
            }
            eprintln!("Loaded {} servers", servers.len());
            let mut rows: Vec<(Server, ServerInfo)> = servers.into_iter().map(|s| {
                let info = listed_info(&s);
                (s, info)
            }).collect();
            rows.sort_by(|a, b| b.0.score.cmp(&a.0.score));

            println!("{:>3}  {:<2}  {:<15}  {:>5}  {:>7}  {:<22}  PROTOCOLS", "#", "CC", "IP", "MS", "MBPS", "HOST");
            for (i, (s, p)) in rows.iter().enumerate() {
                println!("{:>3}  {:<2}  {:<15}  {:>5}  {:>7.1}  {:<22}  {}", i, s.country, s.ip, p.ms, s.speed as f64 / 1e6, s.host, p.protos(s));
            }
            eprintln!("{} reachable", rows.len());
            save_cache(&rows.iter().map(|(s, p)| (s.clone(), p.protos(s))).collect::<Vec<_>>())?;
        }
        Some("connect") => {
            let rows = load_cache()?;
            let idx = args.get(1).and_then(|a| a.parse::<usize>().ok()).unwrap_or(0);
            let (s, protos) = rows.get(idx).ok_or("no such server, see `sevpn list`")?;
            println!("Connecting to {} ...", s.host);
            match connect(s, protos, flag(&args, "-p"))? {
                (Conn::Ovpn(mut child), p) => {
                    println!("Connected via {p}. Ctrl+C to disconnect");
                    child.wait()?;
                }
                (_, p) => println!("Connected via {p}. Disconnect: sevpn disconnect"),
            }
        }
        Some("disconnect") => disconnect(None),
        Some("web") => web::serve(args.get(1).map_or("0.0.0.0:8080", String::as_str))?,
        _ => eprintln!(
            "usage:\n  sevpn                              desktop GUI\n  sevpn gui\n  \
             sevpn tui                          terminal UI\n  \
             sevpn list [-c JP]                 list VPN Gate servers\n  \
             sevpn connect [N] [-p se|ovpn-tcp|ovpn-udp]\n  sevpn disconnect\n  \
             sevpn web [ADDR]                   LAN web UI (default 0.0.0.0:8080)"
        ),
    }
    Ok(())
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_v2_list() {
        let body = "v2\n            1.2.3.4\t1195\tJP\tJapan\t2000000\t1\t1\tudp\t100\t5\th1\n            5.6.7.8\t443\tKR\tKorea\t900000\t2\t2\ttcp\t50\t9\th2\n";
        let s = parse(body);
        assert_eq!(s.len(), 2);
        // UDP config: the SE-VPN/TCP port isn't published, so it falls back to 443.
        assert_eq!((s[0].ip.as_str(), s[0].country.as_str(), s[0].udp, s[0].tcp), ("1.2.3.4", "JP", 1195, 443));
        assert_eq!((s[0].host.as_str(), s[0].score, s[0].speed, s[0].ping_ms), ("h1", 100, 2_000_000, 5));
        assert_eq!((s[1].udp, s[1].tcp, s[1].host.as_str()), (0, 443, "h2"));
        assert_eq!(listed_info(&s[0]).ms, 5);
    }

    #[test]
    fn rejects_unknown_format() {
        assert!(parse("*vpn_servers\nh1,1.2.3.4,100\n*\n").is_empty());
        assert!(parse("").is_empty());
    }

    #[test]
    fn tolerates_short_and_old_lines() {
        // Seven fields = the first v2 revision (no proto/score/ping/host yet).
        let s = parse("v2\n1.2.3.4\t443\tJP\tJapan\t1\t1\t1\n9.9.9.9\tbad\n");
        assert_eq!(s.len(), 1);
        assert_eq!((s[0].tcp, s[0].udp, s[0].host.as_str()), (443, 0, "1.2.3.4"));
    }

}

