use crate::*;
use eframe::egui::{
    epaint::{TessellationOptions, Tessellator},
    text::{LayoutJob, TextFormat, TextWrapping},
    Align, Align2, CentralPanel, Color32, ComboBox, Context, CornerRadius, CursorIcon, FontData, FontDefinitions,
    FontFamily, FontId, Frame, Galley, Grid, Key, Layout, Margin, Mesh, Painter, Pos2, Rect, Response, RichText,
    ScrollArea, Sense, Shadow, Shape, SidePanel, Stroke, StrokeKind, TextEdit, TextStyle, Theme, Ui, Vec2,
    ViewportBuilder, ViewportCommand, Visuals, Window, pos2, vec2,
};
use eframe::{App, NativeOptions};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc::{channel, Receiver, Sender},
    Arc, Mutex,
};

// ---------- look ----------
// Same palette as the openworld Android app (ui/theme/Theme.kt): lavender background, white cards,
// indigo gradient accent. Follows the system light/dark setting like the app does.

#[derive(Clone, Copy)]
struct Pal {
    bg: Color32,
    card: Color32,
    card_muted: Color32,
    border: Color32,
    primary: Color32,
    primary_deep: Color32,
    primary_wash: Color32,
    text: Color32,
    text_dim: Color32,
    tooltip: Color32,
    good: Color32,
    fair: Color32,
    poor: Color32,
    danger: Color32,
    dark: bool,
}

const fn rgb(v: u32) -> Color32 {
    Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

const LIGHT: Pal = Pal {
    bg: rgb(0xECEFF7),
    card: rgb(0xFFFFFF),
    card_muted: rgb(0xF4F5FB),
    border: rgb(0xE2E5F1),
    primary: rgb(0x7B7FF2),
    primary_deep: rgb(0x5B5BD6),
    primary_wash: rgb(0xE6E7FC),
    text: rgb(0x1E2133),
    text_dim: rgb(0x8A90A6),
    tooltip: rgb(0x2A2D38),
    good: rgb(0x2EBD59),
    fair: rgb(0xF2A12E),
    poor: rgb(0xE5484D),
    danger: rgb(0xD9434A),
    dark: false,
};

const DARK: Pal = Pal {
    bg: rgb(0x11131C),
    card: rgb(0x1B1E2B),
    card_muted: rgb(0x232738),
    border: rgb(0x2A2E40),
    primary: rgb(0x8E91F7),
    primary_deep: rgb(0x6466E0),
    primary_wash: rgb(0x262A4A),
    text: rgb(0xE9EBF5),
    text_dim: rgb(0x9198B0),
    tooltip: rgb(0x3A3E52),
    good: rgb(0x3DD06A),
    fair: rgb(0xF5B04A),
    poor: rgb(0xF0656A),
    danger: rgb(0xF0656A),
    dark: true,
};

fn pal(ctx: &Context) -> Pal {
    if ctx.theme() == Theme::Dark { DARK } else { LIGHT }
}

fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("bold".into()))
}

fn regular(size: f32) -> FontId {
    FontId::proportional(size)
}

/// The cards' soft indigo shadow; in dark mode a border stands in for it.
fn card_shadow() -> Shadow {
    Shadow { offset: [0, 4], blur: 18, spread: 0, color: Color32::from_rgba_unmultiplied(0x5B, 0x5B, 0xD6, 0x26) }
}

fn card_frame(c: &Pal) -> Frame {
    Frame::default()
        .fill(c.card)
        .corner_radius(18)
        .inner_margin(Margin::symmetric(16, 14))
        .shadow(if c.dark { Shadow::NONE } else { card_shadow() })
        .stroke(if c.dark { Stroke::new(1.0_f32, c.border) } else { Stroke::NONE })
}

fn paint_card(p: &Painter, rect: Rect, radius: u8, c: &Pal) {
    if !c.dark {
        p.add(card_shadow().as_shape(rect, radius));
    }
    p.rect_filled(rect, radius, c.card);
    if c.dark {
        p.rect_stroke(rect, radius, Stroke::new(1.0_f32, c.border), StrokeKind::Inside);
    }
}

fn lerp(a: Color32, b: Color32, t: f32) -> Color32 {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(m(a.r(), b.r()), m(a.g(), b.g()), m(a.b(), b.b()))
}

/// Fills `shape` (drawn in white) with the corner-to-corner indigo gradient of the app's buttons.
/// egui has no gradient brush: tessellate the shape and recolor its vertices, which keeps the
/// anti-aliased edge (the feather vertices carry their coverage in alpha).
fn paint_gradient(ui: &Ui, shape: Shape, rect: Rect, c: &Pal, alpha: f32) {
    let ctx = ui.ctx();
    let opts: TessellationOptions = ctx.tessellation_options(|o| *o);
    let mut t = Tessellator::new(ctx.pixels_per_point(), opts, ctx.fonts(|f| f.font_image_size()), vec![]);
    let mut mesh = Mesh::default();
    t.tessellate_shape(shape, &mut mesh);
    let d = rect.max - rect.min;
    let len2 = d.length_sq().max(1.0);
    for v in &mut mesh.vertices {
        let k = ((v.pos - rect.min).dot(d) / len2).clamp(0.0, 1.0);
        let cover = v.color.a() as f32 / 255.0 * alpha;
        v.color = lerp(c.primary, c.primary_deep, k).gamma_multiply(cover);
    }
    ui.painter().add(Shape::mesh(mesh));
}

fn arc(p: &Painter, center: Pos2, r: f32, start: f32, sweep: f32, stroke: Stroke) {
    let n = 40;
    let pts: Vec<Pos2> = (0..=n)
        .map(|i| {
            let a = start + sweep * i as f32 / n as f32;
            center + vec2(a.cos(), a.sin()) * r
        })
        .collect();
    // Round caps.
    p.circle_filled(pts[0], stroke.width / 2.0, stroke.color);
    p.circle_filled(pts[n], stroke.width / 2.0, stroke.color);
    p.add(Shape::line(pts, stroke));
}

fn single_line(ui: &Ui, sections: &[(&str, FontId, Color32)], max_w: f32) -> Arc<Galley> {
    let mut job = LayoutJob::default();
    for (text, font, color) in sections {
        job.append(text, 0.0, TextFormat { font_id: font.clone(), color: *color, ..Default::default() });
    }
    job.wrap = TextWrapping::truncate_at_width(max_w.max(10.0));
    ui.fonts(|f| f.layout_job(job))
}

// ---------- data ----------

const PROTOS: [(&str, &str, Option<&str>); 4] = [
    ("Otomatik", "Otomatik", None),
    ("SE-VPN", "SE-VPN", Some("se")),
    ("OpenVPN TCP", "OVPN TCP", Some("ovpn-tcp")),
    ("OpenVPN UDP", "OVPN UDP", Some("ovpn-udp")),
];

const HUB: &str = "VPNGATE";

/// Parallel liveness probes; each waits up to ~20 s on a dead server.
const PROBE_WORKERS: usize = 24;

#[derive(Clone, Default)]
struct Adapter {
    present: bool,
    up: bool,
    ipv4: String,
    rx: u64, // bytes since the adapter came up
    tx: u64,
}

#[cfg(not(windows))]
fn read_adapter() -> Adapter {
    let dir = Path::new("/sys/class/net").join(linux_net::DEV);
    if !dir.exists() {
        return Adapter::default();
    }
    let read = |f: &str| fs::read_to_string(dir.join(f)).unwrap_or_default().trim().to_string();
    let flags = u32::from_str_radix(read("flags").trim_start_matches("0x"), 16).unwrap_or(0);
    let ipv4 = Command::new("ip")
        .args(["-4", "-o", "addr", "show", "dev", linux_net::DEV])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    let ipv4 = ipv4.split_whitespace().skip_while(|w| *w != "inet").nth(1).unwrap_or("").to_string();
    Adapter {
        present: true,
        up: flags & 1 != 0,
        ipv4,
        rx: read("statistics/rx_bytes").parse().unwrap_or(0),
        tx: read("statistics/tx_bytes").parse().unwrap_or(0),
    }
}

#[cfg(windows)]
fn read_adapter() -> Adapter {
    Adapter::default()
}

fn is_admin() -> bool {
    cfg!(windows) || Command::new("id").arg("-u").output().is_ok_and(|o| o.stdout.starts_with(b"0\n"))
}

const POLICY: &str = "/usr/share/polkit-1/actions/com.sevpn.gui.policy";

/// Reruns the GUI as root behind polkit's password dialog and waits for it. False when there is
/// nothing to show a window on, pkexec is missing or the user cancelled: the caller then carries on
/// unprivileged.
#[cfg(not(windows))]
fn elevate() -> bool {
    let Ok(exe) = env::current_exe() else { return false };
    if env::var_os("DISPLAY").is_none() {
        return false; // root can't reach the Wayland socket; XWayland is the only way in
    }
    let mut cmd = Command::new("pkexec");
    // The installed policy (allow_gui) keeps DISPLAY/XAUTHORITY itself and names SEVPN in the prompt.
    // Anywhere else (e.g. target/release) pass them through env, since pkexec wipes the environment.
    if !(exe == Path::new("/usr/bin/sevpn") && Path::new(POLICY).exists()) {
        cmd.arg("env");
        for k in ["DISPLAY", "XAUTHORITY"] {
            if let Ok(v) = env::var(k) {
                cmd.arg(format!("{k}={v}"));
            }
        }
    }
    // 126: dialog dismissed, 127: not authorized / pkexec failed.
    cmd.arg(&exe).arg("gui").status().is_ok_and(|s| !matches!(s.code(), Some(126 | 127)))
}

enum Msg {
    List(Result<(Vec<Server>, Option<String>), String>),
    Connected(ConnResult, String),
    Disconnected(Option<String>), // note to show, None = plain disconnect
    Health(Adapter, Option<(String, bool)>), // adapter, (SE host, still established)
    Probed(String, Option<Duration>),         // host, time to a real answer
}

#[derive(Clone, Copy, PartialEq)]
enum Act {
    Connect,
    Disconnect,
    DisconnectAll,
    Refresh,
    Props,
    About,
}

#[derive(Clone, Copy, PartialEq)]
enum Probe {
    Pending,
    Alive(Duration),
    Dead,
}

impl Probe {
    fn rank(self) -> (u8, Duration) {
        match self {
            Probe::Alive(d) => (0, d),
            Probe::Pending => (1, Duration::ZERO),
            Probe::Dead => (2, Duration::ZERO),
        }
    }

    /// 0 = not measured, 1 = poor, 2 = fair, 3 = good. Same thresholds as openworld's
    /// `signalLevel`: a full handshake takes 1.2-6.2 s here, median ~2.5 s.
    fn signal(self) -> u8 {
        match self {
            Probe::Alive(d) if d < Duration::from_millis(1800) => 3,
            Probe::Alive(d) if d < Duration::from_millis(3500) => 2,
            Probe::Alive(_) => 1,
            _ => 0,
        }
    }
}

struct Row {
    srv: Server,
    protos: String,
    probe: Probe,
}

/// Traffic over the last health check, for the download/upload cards.
#[derive(Default)]
struct Traffic {
    last: Option<(u64, u64, Instant)>,
    down: f64, // bytes/s
    up: f64,
}

struct GuiApp {
    rows: Vec<Row>,
    countries: Vec<(String, usize)>,
    selected: Option<String>, // host: survives refreshes
    user_picked: bool,        // until the user picks, follow the fastest live server
    scroll_to_sel: bool,
    country: Option<String>,
    search: String,
    proto: usize,
    loading: bool,
    conn: Option<(Conn, String, &'static str, Instant)>, // handle, host, protocol, since
    connecting: Option<String>,
    disconnecting: bool,
    failed: bool, // last connect attempt failed: the status bubble turns red
    msg: (String, bool), // text, is error
    adapter: Adapter,
    traffic: Traffic,
    checking: bool,
    last_check: Instant,
    admin: bool,
    relaunch: Arc<AtomicBool>, // set by the banner button: run() restarts us elevated after the window closes
    props: Option<String>,
    about: bool,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
}

impl GuiApp {
    fn new(ctx: &Context, relaunch: Arc<AtomicBool>) -> Self {
        let (tx, rx) = channel();
        let mut app = GuiApp {
            rows: vec![],
            countries: vec![],
            selected: None,
            user_picked: false,
            scroll_to_sel: false,
            country: None,
            search: String::new(),
            proto: 0,
            loading: false,
            conn: None,
            connecting: None,
            disconnecting: false,
            failed: false,
            msg: ("Hazır".into(), false),
            adapter: Adapter::default(),
            traffic: Traffic::default(),
            checking: false,
            last_check: Instant::now() - Duration::from_secs(60),
            admin: is_admin(),
            relaunch,
            props: None,
            about: false,
            tx,
            rx,
        };
        app.refresh(ctx);
        app
    }

    fn info(&mut self, s: impl Into<String>) {
        self.msg = (s.into(), false);
    }

    fn error(&mut self, s: impl Into<String>) {
        self.msg = (s.into(), true);
    }

    fn refresh(&mut self, ctx: &Context) {
        if self.loading {
            return;
        }
        self.loading = true;
        self.info("VPN Gate sunucu listesi alınıyor...");
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let r = fetch_api().map(|(b, note)| (parse(&b), note)).map_err(|e| e.to_string());
            let _ = tx.send(Msg::List(r));
            ctx.request_repaint();
        });
    }

    fn row(&self, host: &str) -> Option<&Row> {
        self.rows.iter().find(|r| r.srv.host == host)
    }

    fn connected_host(&self) -> Option<&str> {
        self.conn.as_ref().map(|c| c.1.as_str())
    }

    fn status(&self, host: &str) -> Option<(&'static str, bool)> {
        if self.connected_host() == Some(host) {
            Some(("Bağlı", true))
        } else if self.connecting.as_deref() == Some(host) {
            Some(("Bağlanıyor", false))
        } else {
            None
        }
    }

    /// Row indices after country/search filter: live servers first, fastest on top.
    fn visible(&self) -> Vec<usize> {
        let q = self.search.trim().to_lowercase();
        let r = &self.rows;
        let mut v: Vec<usize> = (0..r.len())
            .filter(|&i| {
                let s = &r[i].srv;
                self.country.as_ref().is_none_or(|c| &s.country == c)
                    && (q.is_empty()
                        || s.host.to_lowercase().contains(&q)
                        || s.ip.contains(&q)
                        || country_name(&s.country).to_lowercase().contains(&q))
            })
            .collect();
        v.sort_by_key(|&i| (r[i].probe.rank(), std::cmp::Reverse(r[i].srv.speed)));
        v
    }

    fn can_connect(&self) -> bool {
        self.selected.is_some() && self.connecting.is_none() && !self.disconnecting
    }

    fn act(&mut self, a: Act, ctx: &Context) {
        match a {
            Act::Connect => self.connect(ctx),
            Act::Disconnect => self.disconnect(ctx, false),
            Act::DisconnectAll => self.disconnect(ctx, true),
            Act::Refresh => self.refresh(ctx),
            Act::Props => self.props = self.selected.clone(),
            Act::About => self.about = true,
        }
    }

    fn connect(&mut self, ctx: &Context) {
        if !self.can_connect() {
            return;
        }
        let Some(row) = self.selected.as_deref().and_then(|h| self.row(h)) else { return };
        let (srv, protos) = (row.srv.clone(), row.protos.clone());
        let want = PROTOS[self.proto].2;
        let old = self.conn.take().map(|c| c.0);
        self.connecting = Some(srv.host.clone());
        self.failed = false;
        self.info(format!("{} sunucusuna bağlanılıyor ({})...", srv.host, PROTOS[self.proto].0));
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            // One tunnel at a time: switching servers drops the old one first.
            if let Some(c) = old {
                disconnect(Some(c));
            }
            let r = connect(&srv, &protos, want);
            let _ = tx.send(Msg::Connected(r, srv.host));
            ctx.request_repaint();
        });
    }

    /// `all`: also tear down a session this window doesn't own (e.g. left over from a previous run).
    fn disconnect(&mut self, ctx: &Context, all: bool) {
        if self.disconnecting || (self.conn.is_none() && !all) {
            return;
        }
        let c = self.conn.take().map(|c| c.0);
        self.disconnecting = true;
        self.info("Bağlantı kesiliyor...");
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            disconnect(c);
            let _ = tx.send(Msg::Disconnected(None));
            ctx.request_repaint();
        });
    }

    /// VPN Gate tunnels die often; left alone, routes and DNS keep pointing into the dead tunnel.
    fn dropped(&mut self, ctx: &Context) {
        let Some((c, host, _, _)) = self.conn.take() else { return };
        self.disconnecting = true;
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            disconnect(Some(c));
            let _ = tx.send(Msg::Disconnected(Some(format!("{host}: tünel koptu, normal internete dönüldü"))));
            ctx.request_repaint();
        });
    }

    /// Probes every listed server in the background; cards fill in as answers arrive.
    fn start_probe(&mut self, ctx: &Context) {
        let jobs: Vec<(String, String, u16)> = self.rows.iter().map(|r| (r.srv.host.clone(), r.srv.ip.clone(), r.srv.tcp)).collect();
        let jobs = Arc::new(Mutex::new(jobs));
        for _ in 0..PROBE_WORKERS {
            let (jobs, tx, ctx) = (jobs.clone(), self.tx.clone(), ctx.clone());
            std::thread::spawn(move || loop {
                let Some((host, ip, port)) = jobs.lock().unwrap().pop() else { return };
                let _ = tx.send(Msg::Probed(host, probe(&ip, port)));
                ctx.request_repaint();
            });
        }
    }

    fn poll(&mut self, ctx: &Context) {
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::List(Ok((servers, note))) => {
                    self.loading = false;
                    self.rows = servers
                        .into_iter()
                        .map(|s| {
                            let protos = listed_info(&s).protos(&s);
                            Row { srv: s, protos, probe: Probe::Pending }
                        })
                        .collect();
                    self.start_probe(ctx);
                    let mut cc: Vec<(String, usize)> = vec![];
                    for r in &self.rows {
                        match cc.iter_mut().find(|c| c.0 == r.srv.country) {
                            Some(c) => c.1 += 1,
                            None => cc.push((r.srv.country.clone(), 1)),
                        }
                    }
                    cc.sort_by_key(|c| country_name(&c.0));
                    self.countries = cc;
                    if self.selected.as_deref().is_none_or(|h| self.row(h).is_none()) {
                        self.selected = self.visible().first().map(|&i| self.rows[i].srv.host.clone());
                    }
                    let n = self.rows.len();
                    match note {
                        Some(n2) => self.error(format!("{n} sunucu yüklendi — {n2}")),
                        None => self.info(format!("{n} sunucu yüklendi")),
                    }
                }
                Msg::List(Err(e)) => {
                    self.loading = false;
                    self.error(format!("Liste alınamadı: {e}"));
                }
                Msg::Connected(r, host) => {
                    self.connecting = None;
                    match r {
                        Ok((c, proto)) => {
                            self.info(format!("{host} sunucusuna {proto} ile bağlanıldı"));
                            self.conn = Some((c, host, proto, Instant::now()));
                            self.traffic = Traffic::default();
                        }
                        Err(e) => {
                            self.failed = true;
                            self.error(format!("{host}: {e}"));
                        }
                    }
                    self.last_check = Instant::now() - Duration::from_secs(60); // show the adapter right away
                }
                Msg::Disconnected(note) => {
                    self.disconnecting = false;
                    match note {
                        Some(n) => {
                            self.failed = true;
                            self.error(n)
                        }
                        None => self.info("Bağlantı kesildi"),
                    }
                    self.last_check = Instant::now() - Duration::from_secs(60);
                }
                Msg::Probed(host, r) => {
                    if let Some(row) = self.rows.iter_mut().find(|r| r.srv.host == host) {
                        row.probe = r.map_or(Probe::Dead, Probe::Alive);
                    }
                    if !self.user_picked && self.conn.is_none() && self.connecting.is_none() {
                        self.selected = self.visible().first().map(|&i| self.rows[i].srv.host.clone());
                    }
                }
                Msg::Health(a, alive) => {
                    self.checking = false;
                    let now = Instant::now();
                    if let Some((rx, tx, at)) = self.traffic.last {
                        let dt = now.duration_since(at).as_secs_f64().max(0.1);
                        self.traffic.down = a.rx.saturating_sub(rx) as f64 / dt;
                        self.traffic.up = a.tx.saturating_sub(tx) as f64 / dt;
                    }
                    self.traffic.last = Some((a.rx, a.tx, now));
                    self.adapter = a;
                    if let Some((host, false)) = alive {
                        if self.connected_host() == Some(host.as_str()) {
                            self.dropped(ctx);
                        }
                    }
                }
            }
        }

        if let Some((Conn::Ovpn(child), ..)) = &mut self.conn {
            if !matches!(child.try_wait(), Ok(None)) {
                self.dropped(ctx);
            }
        }

        if !self.checking && self.last_check.elapsed() > Duration::from_secs(3) {
            self.checking = true;
            self.last_check = Instant::now();
            let se = match &self.conn {
                Some((Conn::Se, host, ..)) => Some(host.clone()),
                _ => None,
            };
            let (tx, ctx) = (self.tx.clone(), ctx.clone());
            std::thread::spawn(move || {
                let alive = se.map(|h| (h, se_established()));
                let _ = tx.send(Msg::Health(read_adapter(), alive));
                ctx.request_repaint();
            });
        }
    }

    fn keys(&mut self, ctx: &Context) -> Option<Act> {
        if ctx.wants_keyboard_input() {
            return None;
        }
        let (down, up, enter, f5) = ctx.input(|i| {
            (i.key_pressed(Key::ArrowDown), i.key_pressed(Key::ArrowUp), i.key_pressed(Key::Enter), i.key_pressed(Key::F5))
        });
        if down || up {
            let vis = self.visible();
            let cur = self.selected.as_deref().and_then(|h| vis.iter().position(|&i| self.rows[i].srv.host == h));
            let next = match cur {
                None => 0,
                Some(c) if down => (c + 1).min(vis.len().saturating_sub(1)),
                Some(c) => c.saturating_sub(1),
            };
            if let Some(&i) = vis.get(next) {
                self.selected = Some(self.rows[i].srv.host.clone());
                self.user_picked = true;
                self.scroll_to_sel = true;
            }
        }
        if f5 {
            Some(Act::Refresh)
        } else if enter {
            Some(Act::Connect)
        } else {
            None
        }
    }

    // ---------- left column: brand, power button, status ----------

    fn home(&mut self, ui: &mut Ui, c: &Pal, act: &mut Option<Act>) {
        // Top bar: "se" + indigo "vpn", about button, refresh pill.
        ui.horizontal(|ui| {
            let g = single_line(ui, &[("se", bold(21.0), c.text), ("vpn", bold(21.0), c.primary_deep)], 200.0);
            let (r, _) = ui.allocate_exact_size(vec2(g.size().x, 40.0), Sense::hover());
            ui.painter().galley(pos2(r.left(), r.center().y - g.size().y / 2.0), g, c.text);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if pill(ui, c, "Yenile", !self.loading, self.loading).clicked() {
                    *act = Some(Act::Refresh);
                }
                ui.add_space(4.0);
                if square_button(ui, c, "ℹ").on_hover_text("SEVPN hakkında").clicked() {
                    *act = Some(Act::About);
                }
            });
        });

        if !self.admin {
            ui.add_space(14.0);
            card_frame(c).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new("Yönetici yetkisi yok").font(bold(14.0)).color(c.fair));
                ui.add_space(2.0);
                ui.label(
                    RichText::new("Liste görüntülenebilir, ama bağlanmak için rota ve DNS ayarı gerekir.")
                        .size(12.0)
                        .color(c.text_dim),
                );
                if !cfg!(windows) {
                    ui.add_space(8.0);
                    if pill(ui, c, "Yönetici olarak yeniden başlat", true, false).clicked() {
                        self.relaunch.store(true, Ordering::Relaxed);
                        ui.ctx().send_viewport_cmd(ViewportCommand::Close);
                    }
                }
            });
        }

        let connected = self.conn.is_some() && !self.disconnecting;
        let busy = self.connecting.is_some() || self.disconnecting;
        ui.add_space(22.0);
        ui.vertical_centered(|ui| {
            let enabled = !busy && (connected || self.selected.is_some());
            if power_button(ui, c, connected, busy, enabled).clicked() {
                *act = Some(if connected { Act::Disconnect } else { Act::Connect });
            }
            ui.add_space(4.0);
            let (text, bg) = if connected {
                let t = self.conn.as_ref().map_or(0, |x| x.3.elapsed().as_secs());
                (format!("Bağlandı · {:02}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60), c.good)
            } else if self.disconnecting {
                ("Bağlantı kesiliyor…".into(), c.tooltip)
            } else if self.connecting.is_some() {
                ("Bağlanıyor…".into(), c.tooltip)
            } else if self.failed {
                ("Bağlantı başarısız".into(), c.danger)
            } else if self.selected.is_none() {
                ("Bağlı değil".into(), c.tooltip)
            } else {
                ("Bağlanmak için tıklayın".into(), c.tooltip)
            };
            tooltip(ui, &text, bg);
            ui.add_space(10.0);
            ui.label(RichText::new(&self.msg.0).size(12.5).color(if self.msg.1 { c.danger } else { c.text_dim }));
        });

        if let (true, Some((conn, _, proto, _))) = (connected, &self.conn) {
            ui.add_space(16.0);
            let ip = if self.adapter.ipv4.is_empty() { "-".to_string() } else { self.adapter.ipv4.clone() };
            ui.vertical_centered(|ui| {
                ui.label(RichText::new(format!("⚡ {proto}  ·  {ip}")).size(12.0).color(c.good));
            });
            if matches!(conn, Conn::Se) && self.adapter.present && self.adapter.up {
                ui.add_space(10.0);
                ui.columns(2, |cols| {
                    speed_box(&mut cols[0], c, "↓", "İndirme", self.traffic.down, self.adapter.rx);
                    speed_box(&mut cols[1], c, "↑", "Yükleme", self.traffic.up, self.adapter.tx);
                });
            }
        }

        ui.add_space(18.0);
        card_frame(c).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("Protokol").font(bold(14.0)).color(c.text));
            ui.add_space(8.0);
            let n = PROTOS.len() as f32;
            let gap = 6.0;
            let w = (ui.available_width() - gap * (n - 1.0)) / n;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for (i, (_, short, _)) in PROTOS.iter().enumerate() {
                    if chip(ui, c, short, self.proto == i, w).clicked() {
                        self.proto = i;
                    }
                }
            });
        });

        let pending = self.rows.iter().filter(|r| r.probe == Probe::Pending).count();
        if pending > 0 {
            ui.add_space(14.0);
            let total = self.rows.len();
            card_frame(c).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Sunucular test ediliyor").size(13.0).color(c.text_dim));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new(format!("{}/{total}", total - pending)).size(12.0).color(c.text_dim));
                    });
                });
                ui.add_space(8.0);
                let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 4.0), Sense::hover());
                ui.painter().rect_filled(r, 2, c.border);
                let f = (total - pending) as f32 / total.max(1) as f32;
                ui.painter().rect_filled(Rect::from_min_size(r.min, vec2(r.width() * f, 4.0)), 2, c.primary);
            });
        }

        if let Some(row) = self.selected.as_deref().and_then(|h| self.row(h)) {
            ui.add_space(20.0);
            ui.label(RichText::new("Seçili sunucu").font(bold(15.0)).color(c.text));
            ui.add_space(8.0);
            let st = self.status(&row.srv.host);
            if server_card(ui, c, row, true, st).double_clicked() {
                *act = Some(Act::Connect);
            }
        }

        ui.add_space(22.0);
        ui.vertical_centered(|ui| {
            ui.label(
                RichText::new(
                    "Sunucular VPN Gate gönüllüleri tarafından işletilir. Trafiğiniz sunucu sahibi tarafından görülebilir.",
                )
                .size(11.0)
                .color(c.text_dim),
            );
        });
        ui.add_space(12.0);
    }

    // ---------- right column: locations ----------

    fn locations(&mut self, ui: &mut Ui, c: &Pal, act: &mut Option<Act>) {
        ui.horizontal(|ui| {
            ui.set_min_height(40.0);
            ui.label(RichText::new("Konumlar").font(bold(18.0)).color(c.text));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let alive = self.rows.iter().filter(|r| matches!(r.probe, Probe::Alive(_))).count();
                ui.label(RichText::new(format!("{alive} canlı / {} sunucu", self.rows.len())).size(12.5).color(c.text_dim));
            });
        });
        ui.add_space(10.0);

        ui.horizontal(|ui| {
            let combo_w = 170.0;
            let search_w = (ui.available_width() - combo_w - 10.0).max(120.0);
            Frame::default()
                .fill(c.card)
                .corner_radius(14)
                .stroke(Stroke::new(1.0_f32, c.border))
                .inner_margin(Margin::symmetric(12, 9))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("🔍").color(c.text_dim));
                        ui.add(
                            TextEdit::singleline(&mut self.search)
                                .hint_text("Ülke, ana bilgisayar veya IP ara")
                                .frame(false)
                                .desired_width(search_w - 50.0),
                        );
                    });
                });
            ui.add_space(4.0);
            let all = format!("Tüm ülkeler ({})", self.rows.len());
            let text = self.country.as_deref().map(country_name).unwrap_or_else(|| all.clone());
            ComboBox::from_id_salt("country").selected_text(text).width(combo_w - 16.0).height(420.0).show_ui(ui, |ui| {
                ui.selectable_value(&mut self.country, None, all);
                for (cc, n) in &self.countries {
                    ui.selectable_value(&mut self.country, Some(cc.clone()), format!("{} ({n})", country_name(cc)));
                }
            });
        });
        ui.add_space(14.0);

        let vis = self.visible();
        if vis.is_empty() {
            let text = if self.loading {
                "Sunucu listesi yükleniyor..."
            } else if self.rows.is_empty() {
                "Liste boş. Yenile'ye basın (F5)."
            } else {
                "Aramayla eşleşen sunucu yok"
            };
            card_frame(c).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    if self.loading {
                        ui.add(eframe::egui::Spinner::new().size(18.0).color(c.primary));
                        ui.add_space(8.0);
                    }
                    ui.label(RichText::new(text).size(14.0).color(c.text_dim));
                });
            });
            return;
        }

        let (mut clicked, mut double, mut menu) = (None, false, None);
        ScrollArea::vertical().id_salt("srv").auto_shrink([false, false]).show(ui, |ui| {
            // Room for the card shadows on the sides.
            Frame::default().inner_margin(Margin { left: 4, right: 10, top: 2, bottom: 16 }).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 12.0;
                for &i in &vis {
                    let row = &self.rows[i];
                    let host = &row.srv.host;
                    let sel = self.selected.as_ref() == Some(host);
                    let resp = server_card(ui, c, row, sel, self.status(host));
                    if sel && self.scroll_to_sel {
                        resp.scroll_to_me(None);
                    }
                    if resp.clicked() || resp.secondary_clicked() {
                        clicked = Some(host.clone());
                    }
                    if resp.double_clicked() {
                        clicked = Some(host.clone());
                        double = true;
                    }
                    resp.context_menu(|ui| {
                        let connected = self.connected_host() == Some(host.as_str());
                        let mut item = |ui: &mut Ui, enabled: bool, label: &str, a: Act| {
                            if ui.add_enabled(enabled, eframe::egui::Button::new(label)).clicked() {
                                menu = Some((host.clone(), a));
                                ui.close_menu();
                            }
                        };
                        item(ui, self.connecting.is_none() && !connected, "Bağlan", Act::Connect);
                        item(ui, connected, "Bağlantıyı kes", Act::Disconnect);
                        item(ui, !self.disconnecting, "Tüm bağlantıları kes", Act::DisconnectAll);
                        ui.separator();
                        item(ui, true, "Özellikler...", Act::Props);
                    });
                }
            });
        });
        self.scroll_to_sel = false;
        if let Some(h) = clicked {
            self.selected = Some(h);
            self.user_picked = true;
        }
        if double {
            *act = Some(Act::Connect);
        }
        if let Some((h, a)) = menu {
            self.selected = Some(h);
            self.user_picked = true;
            *act = Some(a);
        }
    }

    // ---------- dialogs ----------

    fn props_window(&mut self, ctx: &Context, c: &Pal, act: &mut Option<Act>) {
        let Some(host) = self.props.clone() else { return };
        let Some(r) = self.row(&host) else {
            self.props = None;
            return;
        };
        let s = &r.srv;
        let (st, st_color) = match self.status(&host) {
            Some((t, true)) => (t, c.good),
            Some((t, false)) => (t, c.fair),
            None => ("Bağlı değil", c.text_dim),
        };
        let probe = match r.probe {
            Probe::Pending => "yoklanıyor…".to_string(),
            Probe::Alive(d) => format!("{} ms", d.as_millis()),
            Probe::Dead => "yanıt yok".to_string(),
        };
        let fields: Vec<(&str, String)> = vec![
            ("Ana bilgisayar", s.host.clone()),
            ("IP adresi", s.ip.clone()),
            ("Port (SE-VPN / OpenVPN TCP)", s.tcp.to_string()),
            ("OpenVPN UDP portu", if s.udp > 0 { s.udp.to_string() } else { "-".into() }),
            ("Sanal hub", HUB.into()),
            ("Kullanıcı adı", "vpn (anonim)".into()),
            ("Ülke", format!("{} ({})", country_name(&s.country), s.country)),
            ("Yanıt süresi", probe),
            ("Ping (liste)", format!("{} ms", s.ping_ms)),
            ("Hat hızı", fmt_speed(s.speed)),
            ("Skor", s.score.to_string()),
            ("Protokoller", r.protos.clone()),
        ];
        let can_connect = self.connecting.is_none() && self.connected_host() != Some(host.as_str());
        let (mut close, mut go) = (false, false);
        dialog(ctx, c, "props").show(ctx, |ui| {
            ui.set_width(360.0);
            ui.horizontal(|ui| {
                flag_circle(ui, c, &s.country, 38.0);
                ui.vertical(|ui| {
                    ui.label(RichText::new(country_name(&s.country)).font(bold(16.0)).color(c.text));
                    ui.label(RichText::new(st).size(12.0).color(st_color));
                });
            });
            ui.add_space(12.0);
            Frame::default().fill(c.card_muted).corner_radius(14).inner_margin(Margin::same(14)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                Grid::new("props").num_columns(2).spacing([16.0, 7.0]).show(ui, |ui| {
                    for (k, v) in &fields {
                        ui.label(RichText::new(*k).size(12.0).color(c.text_dim));
                        ui.label(RichText::new(v).size(12.5).color(c.text));
                        ui.end_row();
                    }
                });
            });
            ui.add_space(14.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if can_connect && pill(ui, c, "Bağlan", true, false).clicked() {
                    go = true;
                }
                ui.add_space(4.0);
                if soft_button(ui, c, "Kapat").clicked() {
                    close = true;
                }
            });
        });
        if go {
            self.selected = Some(host);
            *act = Some(Act::Connect);
            close = true;
        }
        if close || ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.props = None;
        }
    }

    fn about_window(&mut self, ctx: &Context, c: &Pal) {
        if !self.about {
            return;
        }
        let mut close = false;
        dialog(ctx, c, "about").show(ctx, |ui| {
            ui.set_width(340.0);
            ui.vertical_centered(|ui| {
                let g = single_line(ui, &[("se", bold(26.0), c.text), ("vpn", bold(26.0), c.primary_deep)], 300.0);
                ui.label(g);
                ui.label(RichText::new(format!("Sürüm {}", env!("CARGO_PKG_VERSION"))).size(12.0).color(c.text_dim));
                ui.add_space(10.0);
                ui.label(RichText::new("VPN Gate sunucu listesi ve VPN istemcisi.").color(c.text));
                ui.label(
                    RichText::new("Bağlantı motoru: SoftEther VPN Client (vpncmd) veya OpenVPN.").size(12.0).color(c.text_dim),
                );
                ui.add_space(14.0);
                if pill(ui, c, "Tamam", true, false).clicked() {
                    close = true;
                }
            });
        });
        if close || ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.about = false;
        }
    }
}

// ---------- components ----------

/// Indigo gradient pill button (the app's "Refresh"). `busy` swaps the icon for a spinner.
fn pill(ui: &mut Ui, c: &Pal, text: &str, enabled: bool, busy: bool) -> Response {
    let g = single_line(ui, &[(text, bold(13.5), Color32::WHITE)], 400.0);
    let icon_w = if busy || text == "Yenile" { 22.0 } else { 0.0 };
    let size = vec2(g.size().x + icon_w + 32.0, 40.0);
    let (rect, resp) = ui.allocate_exact_size(size, if enabled { Sense::click() } else { Sense::hover() });
    let alpha = if !enabled { 0.7 } else if resp.is_pointer_button_down_on() { 0.85 } else { 1.0 };
    paint_gradient(ui, Shape::rect_filled(rect, 14, Color32::WHITE), rect, c, alpha);
    if resp.hovered() && enabled {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let p = ui.painter();
    let mut x = rect.left() + 16.0;
    if busy {
        let t = ui.input(|i| i.time) as f32;
        arc(p, pos2(x + 8.0, rect.center().y), 7.0, t * 6.0, 4.0, Stroke::new(2.0_f32, Color32::WHITE));
        ui.ctx().request_repaint();
        x += icon_w;
    } else if icon_w > 0.0 {
        p.text(pos2(x + 8.0, rect.center().y), Align2::CENTER_CENTER, "🔄", regular(15.0), Color32::WHITE);
        x += icon_w;
    }
    p.galley(pos2(x, rect.center().y - g.size().y / 2.0), g, Color32::WHITE);
    resp
}

/// Rounded square icon button on a pale indigo wash.
fn square_button(ui: &mut Ui, c: &Pal, icon: &str) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(40.0, 40.0), Sense::click());
    let fill = if resp.hovered() { lerp(c.primary_wash, c.primary, 0.12) } else { c.primary_wash };
    ui.painter().rect_filled(rect, 14, fill);
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, icon, bold(17.0), c.primary_deep);
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp
}

fn soft_button(ui: &mut Ui, c: &Pal, text: &str) -> Response {
    let g = single_line(ui, &[(text, bold(13.5), c.primary_deep)], 400.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(g.size().x + 32.0, 40.0), Sense::click());
    let fill = if resp.hovered() { lerp(c.primary_wash, c.primary, 0.12) } else { c.primary_wash };
    ui.painter().rect_filled(rect, 14, fill);
    ui.painter().galley(rect.center() - g.size() / 2.0, g, c.primary_deep);
    resp
}

/// Segmented-control chip: gradient when selected.
fn chip(ui: &mut Ui, c: &Pal, text: &str, selected: bool, w: f32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 34.0), Sense::click());
    let color = if selected {
        paint_gradient(ui, Shape::rect_filled(rect, 11, Color32::WHITE), rect, c, 1.0);
        Color32::WHITE
    } else {
        let fill = if resp.hovered() { c.primary_wash } else { c.card_muted };
        ui.painter().rect_filled(rect, 11, fill);
        if resp.hovered() { c.primary_deep } else { c.text_dim }
    };
    let g = single_line(ui, &[(text, bold(12.0), color)], w - 6.0);
    ui.painter().galley(rect.center() - g.size() / 2.0, g, color);
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp
}

/// The big power button: soft white halo, indigo gradient ring; the inner disc fills in when
/// connected, and an arc spins around the ring while connecting.
fn power_button(ui: &mut Ui, c: &Pal, connected: bool, busy: bool, enabled: bool) -> Response {
    let (rect, _) = ui.allocate_exact_size(vec2(220.0, 220.0), Sense::hover());
    let center = rect.center();
    let p = ui.painter();
    let halo = Rect::from_center_size(center, vec2(200.0, 200.0));
    if !c.dark {
        p.add(Shadow { offset: [0, 6], blur: 30, spread: 0, color: Color32::from_rgba_unmultiplied(0x5B, 0x5B, 0xD6, 0x38) }.as_shape(halo, 100));
    }
    p.circle_filled(center, 100.0, c.card);
    if c.dark {
        p.circle_stroke(center, 100.0, Stroke::new(1.0_f32, c.border));
    }
    if busy {
        let t = ui.input(|i| i.time) as f32;
        let a = (t / 1.1).fract() * std::f32::consts::TAU;
        arc(p, center, 106.0, a, std::f32::consts::FRAC_PI_2, Stroke::new(5.0_f32, c.primary));
        ui.ctx().request_repaint();
    }

    let id = ui.id().with("power");
    let ring = Rect::from_center_size(center, vec2(150.0, 150.0));
    let resp = ui.interact(ring, id, if enabled { Sense::click() } else { Sense::hover() });
    let alpha = if !enabled { 0.5 } else if resp.is_pointer_button_down_on() { 0.85 } else { 1.0 };
    paint_gradient(ui, Shape::circle_filled(center, 75.0, Color32::WHITE), ring, c, alpha);

    let fill = ui.ctx().animate_bool(id.with("fill"), connected);
    let p = ui.painter();
    if fill < 1.0 {
        p.circle_filled(center, 56.0, c.primary_wash.gamma_multiply((1.0 - fill) * if enabled { 1.0 } else { 0.6 }));
    }
    let icon = lerp(c.primary_deep, Color32::WHITE, fill);
    let st = Stroke::new(5.0_f32, icon);
    // Power symbol: an open ring and a bar through the gap at the top.
    arc(p, center + vec2(0.0, 2.0), 20.0, -std::f32::consts::FRAC_PI_2 + 0.75, std::f32::consts::TAU - 1.5, st);
    p.line_segment([center + vec2(0.0, -24.0), center + vec2(0.0, -2.0)], st);
    p.circle_filled(center + vec2(0.0, -24.0), 2.5, icon);
    p.circle_filled(center + vec2(0.0, -2.0), 2.5, icon);
    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp
}

/// Dark status bubble with an arrow pointing up at the power button.
fn tooltip(ui: &mut Ui, text: &str, bg: Color32) {
    let g = single_line(ui, &[(text, bold(14.0), Color32::WHITE)], 320.0);
    let size = vec2(g.size().x + 36.0, g.size().y + 20.0 + 8.0);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let p = ui.painter();
    let top = rect.center_top();
    p.add(Shape::convex_polygon(vec![top, top + vec2(8.0, 8.0), top + vec2(-8.0, 8.0)], bg, Stroke::NONE));
    let body = Rect::from_min_max(pos2(rect.left(), rect.top() + 8.0), rect.max);
    p.rect_filled(body, 12, bg);
    p.galley(body.center() - g.size() / 2.0, g, Color32::WHITE);
}

fn speed_box(ui: &mut Ui, c: &Pal, icon: &str, label: &str, rate: f64, total: u64) {
    card_frame(c).inner_margin(Margin::symmetric(14, 12)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::hover());
            ui.painter().rect_filled(r, 7, c.primary_wash);
            ui.painter().text(r.center(), Align2::CENTER_CENTER, icon, bold(13.0), c.primary_deep);
            ui.label(RichText::new(label).size(12.0).color(c.text_dim));
        });
        ui.add_space(6.0);
        ui.label(RichText::new(format!("{}/s", fmt_bytes(rate as u64))).font(bold(16.0)).color(c.text));
        ui.label(RichText::new(format!("Toplam {}", fmt_bytes(total))).size(11.0).color(c.text_dim));
    });
}

/// Round "flag": the country code on a muted disc (egui's emoji font has no flag glyphs).
fn flag_circle(ui: &mut Ui, c: &Pal, cc: &str, size: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    paint_flag(ui.painter(), c, rect.center(), cc, size);
}

fn paint_flag(p: &Painter, c: &Pal, center: Pos2, cc: &str, size: f32) {
    p.circle_filled(center, size / 2.0, c.primary_wash);
    p.circle_stroke(center, size / 2.0, Stroke::new(1.0_f32, c.border));
    let code = if cc.len() == 2 { cc.to_uppercase() } else { "🌐".into() };
    p.text(center, Align2::CENTER_CENTER, code, bold(size * 0.34), c.primary_deep);
}

/// Three vertical signal bars, filled ones in the level's color.
fn paint_signal(p: &Painter, c: &Pal, right_bottom: Pos2, level: u8) {
    let color = match level {
        3 => c.good,
        2 => c.fair,
        1 => c.poor,
        _ => c.text_dim,
    };
    for (i, h) in [9.0, 14.0, 19.0].iter().enumerate() {
        let x = right_bottom.x - 18.0 + i as f32 * 7.0;
        let r = Rect::from_min_max(pos2(x, right_bottom.y - h), pos2(x + 4.0, right_bottom.y));
        p.rect_filled(r, 2, if (i as u8) < level { color } else { c.border });
    }
}

/// The app's server card: flag, country (+ host), detail line, status, signal, selection dot.
fn server_card(ui: &mut Ui, c: &Pal, row: &Row, selected: bool, status: Option<(&str, bool)>) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 66.0), Sense::click());
    if !ui.is_rect_visible(rect) {
        return resp;
    }
    let s = &row.srv;
    let mut p = ui.painter().clone();
    if row.probe == Probe::Dead {
        p.set_opacity(0.55); // listed as up but didn't answer: keep it, dimmed
    }
    paint_card(&p, rect, 18, c);
    if selected {
        p.rect_stroke(rect, 18, Stroke::new(1.5_f32, c.primary), StrokeKind::Inside);
    } else if resp.hovered() {
        p.rect_stroke(rect, 18, Stroke::new(1.0_f32, c.primary.gamma_multiply(0.5)), StrokeKind::Inside);
    }
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }

    paint_flag(&p, c, pos2(rect.left() + 16.0 + 19.0, rect.center().y), &s.country, 38.0);

    // Right side, from the edge inwards: selection dot, signal bars, status badge.
    let dot = pos2(rect.right() - 22.0, rect.center().y);
    if selected {
        p.circle_filled(dot, 6.0, c.primary);
    } else {
        p.circle_stroke(dot, 5.25, Stroke::new(1.5_f32, c.text_dim.gamma_multiply(0.6)));
    }
    paint_signal(&p, c, pos2(dot.x - 16.0, rect.center().y + 9.5), row.probe.signal());
    let mut text_right = dot.x - 16.0 - 18.0 - 12.0;
    if let Some((label, ok)) = status {
        let color = if ok { c.good } else { c.fair };
        let g = single_line(ui, &[(label, bold(11.0), color)], 100.0);
        let badge = Rect::from_min_size(
            pos2(text_right - g.size().x - 16.0, rect.center().y - 11.0),
            vec2(g.size().x + 16.0, 22.0),
        );
        p.rect_filled(badge, 11, color.gamma_multiply(0.15));
        p.galley(badge.center() - g.size() / 2.0, g, color);
        text_right = badge.left() - 8.0;
    }

    let left = rect.left() + 16.0 + 38.0 + 14.0;
    let max_w = text_right - left;
    let title = single_line(
        ui,
        &[(&country_name(&s.country), bold(15.0), c.text), (&format!("   {}", s.host), regular(11.5), c.text_dim)],
        max_w,
    );
    let probe = match row.probe {
        Probe::Pending => "yoklanıyor…".to_string(),
        Probe::Alive(d) => format!("{} ms", d.as_millis()),
        Probe::Dead => "yanıt yok".to_string(),
    };
    let protos: Vec<&str> = row.protos.split_whitespace().map(|t| t.split(':').next().unwrap_or(t)).collect();
    let detail = [probe, fmt_speed(s.speed), protos.join(" ")].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join("  ·  ");
    let detail = single_line(ui, &[(&detail, regular(11.5), c.text_dim)], max_w);
    let h = title.size().y + 3.0 + detail.size().y;
    let top = rect.center().y - h / 2.0;
    let dy = title.size().y + 3.0;
    p.galley(pos2(left, top), title, c.text);
    p.galley(pos2(left, top + dy), detail, c.text_dim);
    resp
}

fn dialog(ctx: &Context, c: &Pal, id: &str) -> Window<'static> {
    let frame = Frame::default()
        .fill(c.card)
        .corner_radius(20)
        .inner_margin(Margin::same(20))
        .shadow(Shadow { offset: [0, 10], blur: 40, spread: 0, color: Color32::from_black_alpha(if c.dark { 120 } else { 50 }) })
        .stroke(if c.dark { Stroke::new(1.0_f32, c.border) } else { Stroke::NONE });
    let _ = ctx;
    Window::new(id.to_string())
        .title_bar(false)
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .frame(frame)
}

// ---------- formatting ----------

/// Bytes → readable. Input is BYTES, not bits.
fn fmt_bytes(b: u64) -> String {
    let units = ["B", "KB", "MB", "GB", "TB"];
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1024.0 && i < units.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if v < 10.0 && i > 0 { format!("{v:.1} {}", units[i]) } else { format!("{v:.0} {}", units[i]) }
}

/// Line speed (bits/s) → "42 Mbps".
fn fmt_speed(bps: u64) -> String {
    let mbps = bps as f64 / 1e6;
    if mbps >= 10.0 {
        format!("{mbps:.0} Mbps")
    } else if mbps >= 1.0 {
        format!("{mbps:.1} Mbps")
    } else {
        format!("{:.0} Kbps", bps as f64 / 1e3)
    }
}

/// Turkish country name for the codes VPN Gate lists; unknown codes stay as they are.
fn country_name(cc: &str) -> String {
    let name = match cc.to_uppercase().as_str() {
        "JP" => "Japonya",
        "KR" => "Güney Kore",
        "US" => "ABD",
        "TH" => "Tayland",
        "VN" => "Vietnam",
        "RU" => "Rusya",
        "ID" => "Endonezya",
        "CN" => "Çin",
        "TW" => "Tayvan",
        "HK" => "Hong Kong",
        "DE" => "Almanya",
        "FR" => "Fransa",
        "GB" | "UK" => "Birleşik Krallık",
        "NL" => "Hollanda",
        "CA" => "Kanada",
        "IN" => "Hindistan",
        "SG" => "Singapur",
        "PH" => "Filipinler",
        "MY" => "Malezya",
        "AU" => "Avustralya",
        "NZ" => "Yeni Zelanda",
        "BR" => "Brezilya",
        "AR" => "Arjantin",
        "MX" => "Meksika",
        "CL" => "Şili",
        "CO" => "Kolombiya",
        "PE" => "Peru",
        "UA" => "Ukrayna",
        "PL" => "Polonya",
        "TR" => "Türkiye",
        "IR" => "İran",
        "KZ" => "Kazakistan",
        "UZ" => "Özbekistan",
        "TM" => "Türkmenistan",
        "KG" => "Kırgızistan",
        "AZ" => "Azerbaycan",
        "GE" => "Gürcistan",
        "AM" => "Ermenistan",
        "RO" => "Romanya",
        "BG" => "Bulgaristan",
        "RS" => "Sırbistan",
        "HU" => "Macaristan",
        "CZ" => "Çekya",
        "AT" => "Avusturya",
        "CH" => "İsviçre",
        "BE" => "Belçika",
        "ES" => "İspanya",
        "PT" => "Portekiz",
        "IT" => "İtalya",
        "GR" => "Yunanistan",
        "SE" => "İsveç",
        "NO" => "Norveç",
        "FI" => "Finlandiya",
        "DK" => "Danimarka",
        "IE" => "İrlanda",
        "LT" => "Litvanya",
        "LV" => "Letonya",
        "EE" => "Estonya",
        "MD" => "Moldova",
        "BY" => "Belarus",
        "MN" => "Moğolistan",
        "KH" => "Kamboçya",
        "LA" => "Laos",
        "MM" => "Myanmar",
        "BD" => "Bangladeş",
        "PK" => "Pakistan",
        "NP" => "Nepal",
        "LK" => "Sri Lanka",
        "AE" => "BAE",
        "SA" => "Suudi Arabistan",
        "IL" => "İsrail",
        "EG" => "Mısır",
        "ZA" => "Güney Afrika",
        _ => return cc.to_string(),
    };
    name.to_string()
}

// ---------- app ----------

impl App for GuiApp {
    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        self.poll(ctx);
        let mut act = self.keys(ctx);
        let c = pal(ctx);

        SidePanel::left("home")
            .exact_width(390.0)
            .resizable(false)
            .show_separator_line(false)
            .frame(Frame::default().fill(c.bg).inner_margin(Margin { left: 22, right: 10, top: 16, bottom: 0 }))
            .show(ctx, |ui| {
                ScrollArea::vertical().id_salt("home").auto_shrink([false, false]).show(ui, |ui| {
                    // Room for the card shadows on the sides.
                    Frame::default().inner_margin(Margin { left: 2, right: 10, top: 2, bottom: 0 }).show(ui, |ui| {
                        self.home(ui, &c, &mut act);
                    });
                });
            });
        CentralPanel::default()
            .frame(Frame::default().fill(c.bg).inner_margin(Margin { left: 12, right: 12, top: 16, bottom: 0 }))
            .show(ctx, |ui| self.locations(ui, &c, &mut act));

        self.props_window(ctx, &c, &mut act);
        self.about_window(ctx, &c);

        if let Some(a) = act {
            self.act(a, ctx);
        }
        if self.conn.is_some() {
            ctx.request_repaint_after(Duration::from_secs(1)); // uptime clock
        }
    }
}

impl Drop for GuiApp {
    fn drop(&mut self) {
        // Like the TUI: closing the window drops our own tunnel, not someone else's.
        if let Some((c, ..)) = self.conn.take() {
            disconnect(Some(c));
        }
    }
}

fn visuals(c: &Pal) -> Visuals {
    let mut v = if c.dark { Visuals::dark() } else { Visuals::light() };
    v.panel_fill = c.bg;
    v.window_fill = c.card;
    v.faint_bg_color = c.card_muted;
    v.extreme_bg_color = c.card_muted;
    v.override_text_color = Some(c.text);
    v.hyperlink_color = c.primary_deep;
    v.selection.bg_fill = c.primary.gamma_multiply(0.35);
    v.selection.stroke = Stroke::new(1.0_f32, c.primary_deep);
    v.window_corner_radius = CornerRadius::same(16);
    v.menu_corner_radius = CornerRadius::same(12);
    v.window_stroke = Stroke::new(1.0_f32, c.border);
    v.window_shadow = Shadow { offset: [0, 6], blur: 24, spread: 0, color: Color32::from_black_alpha(if c.dark { 110 } else { 40 }) };
    v.popup_shadow = v.window_shadow;
    let w = &mut v.widgets;
    for s in [&mut w.noninteractive, &mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
        s.corner_radius = CornerRadius::same(12);
        s.fg_stroke = Stroke::new(1.0_f32, c.text);
        s.expansion = 0.0;
    }
    w.noninteractive.bg_stroke = Stroke::new(1.0_f32, c.border);
    w.noninteractive.bg_fill = c.card;
    w.inactive.bg_fill = c.card;
    w.inactive.weak_bg_fill = c.card;
    w.inactive.bg_stroke = Stroke::new(1.0_f32, c.border);
    w.hovered.bg_fill = c.primary_wash;
    w.hovered.weak_bg_fill = c.primary_wash;
    w.hovered.bg_stroke = Stroke::new(1.0_f32, c.primary);
    w.hovered.fg_stroke = Stroke::new(1.0_f32, c.primary_deep);
    w.active.bg_fill = c.primary_wash;
    w.active.weak_bg_fill = c.primary_wash;
    w.active.bg_stroke = Stroke::new(1.0_f32, c.primary_deep);
    w.active.fg_stroke = Stroke::new(1.0_f32, c.primary_deep);
    w.open.bg_fill = c.card;
    w.open.weak_bg_fill = c.card;
    w.open.bg_stroke = Stroke::new(1.0_f32, c.primary);
    v
}

fn setup_style(ctx: &Context) {
    // Noto Sans is the closest system font to the app's Roboto; egui's own fonts stay as the
    // fallback for symbols and emoji.
    let mut fonts = FontDefinitions::default();
    let fallback = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let pick = |paths: &[&str]| paths.iter().find_map(|p| fs::read(p).ok());
    let regular = pick(&[
        "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        "C:\\Windows\\Fonts\\segoeui.ttf",
    ]);
    let bold_font = pick(&[
        "/usr/share/fonts/truetype/noto/NotoSans-SemiBold.ttf",
        "/usr/share/fonts/truetype/noto/NotoSans-Bold.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
        "C:\\Windows\\Fonts\\seguisb.ttf",
        "C:\\Windows\\Fonts\\segoeuib.ttf",
    ]);
    if let Some(bytes) = regular {
        fonts.font_data.insert("system".into(), Arc::new(FontData::from_owned(bytes)));
        fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "system".into());
    }
    let mut bold_family = fallback;
    if let Some(bytes) = bold_font {
        fonts.font_data.insert("system-bold".into(), Arc::new(FontData::from_owned(bytes)));
        bold_family.insert(0, "system-bold".into());
    }
    fonts.families.insert(FontFamily::Name("bold".into()), bold_family);
    ctx.set_fonts(fonts);

    // Follow the system theme when it can be read; otherwise (X11, or running as root under pkexec)
    // use the app's main, light look rather than egui's dark default.
    ctx.options_mut(|o| o.fallback_theme = Theme::Light);
    ctx.set_visuals_of(Theme::Light, visuals(&LIGHT));
    ctx.set_visuals_of(Theme::Dark, visuals(&DARK));
    for theme in [Theme::Light, Theme::Dark] {
        ctx.style_mut_of(theme, |s| {
            s.spacing.button_padding = vec2(12.0, 6.0);
            s.spacing.item_spacing = vec2(8.0, 6.0);
            s.spacing.interact_size.y = 30.0;
            s.spacing.combo_height = 420.0;
            for (t, size) in [(TextStyle::Body, 13.5), (TextStyle::Button, 13.5), (TextStyle::Small, 11.0), (TextStyle::Heading, 18.0)] {
                s.text_styles.insert(t, FontId::proportional(size));
            }
        });
    }
}

pub fn run() -> Result<(), Box<dyn Error>> {
    // Connecting needs root (routes, DNS, tap device). Ask for it up front instead of making the user
    // restart with sudo; if they cancel, open the list unprivileged.
    #[cfg(not(windows))]
    if !is_admin() && elevate() {
        return Ok(());
    }
    let relaunch = Arc::new(AtomicBool::new(false));
    let options = NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title("SEVPN")
            .with_app_id("sevpn") // matches StartupWMClass in sevpn.desktop so the dock groups it
            .with_inner_size([1060.0, 720.0])
            .with_min_inner_size([800.0, 520.0]),
        ..Default::default()
    };
    eframe::run_native(
        "SEVPN",
        options,
        Box::new(|cc| {
            setup_style(&cc.egui_ctx);
            Ok(Box::new(GuiApp::new(&cc.egui_ctx, relaunch.clone())))
        }),
    )
    .map_err(|e| e.to_string())?;
    // winit can't open a second event loop in one process: start over as a fresh one, which asks for
    // the password again on its way in.
    #[cfg(unix)]
    if relaunch.load(Ordering::Relaxed) {
        use std::os::unix::process::CommandExt;
        return Err(Command::new(env::current_exe()?).arg("gui").exec().into());
    }
    Ok(())
}
