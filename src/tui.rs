use crate::*;
use ratatui::{
    crossterm::event::{self, Event, KeyCode, KeyEventKind},
    layout::{Constraint::*, Layout, Rect},
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, BorderType, Cell, Gauge, Paragraph, Row, Table, TableState},
    DefaultTerminal, Frame,
};
use std::sync::mpsc::{channel, Receiver, Sender};

const PROTOS: [&str; 4] = ["auto", "se", "ovpn-tcp", "ovpn-udp"];
const SORTS: [&str; 3] = ["score", "ping", "speed"];
const ACCENT: Color = Color::Cyan;

enum Msg {
    Note(String),
    Total(usize),
    Listed(Server, ServerInfo),
    ApiError(String),
    Connected(ConnResult, String),
    SeAlive(String, bool), // host, still established
}

enum Status {
    Idle,
    Info(String),
    Connecting(String),
    Error(String),
}

struct App {
    rows: Vec<(Server, ServerInfo)>,
    total: usize,
    loaded: usize,
    loading_list: bool,
    table: TableState,
    country: Option<String>,
    sort: usize,
    proto: usize,
    conn: Option<(Conn, String, &'static str)>, // handle, host, protocol
    status: Status,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    tick: usize,
    checking: bool, // a SE-VPN health check is in flight
}

pub fn run() -> Result<(), Box<dyn Error>> {
    let mut term = ratatui::init();
    let res = App::new().main_loop(&mut term);
    ratatui::restore();
    res
}

impl App {
    fn new() -> Self {
        let (tx, rx) = channel();
        let mut app = App {
            rows: vec![],
            total: 0,
            loaded: 0,
            loading_list: false,
            table: TableState::default().with_selected(0),
            country: None,
            sort: 0,
            proto: 0,
            conn: None,
            status: Status::Idle,
            tx,
            rx,
            tick: 0,
            checking: false,
        };
        app.refresh();
        app
    }

    fn loading(&self) -> bool {
        self.loading_list
    }

    fn refresh(&mut self) {
        self.rows.clear();
        self.total = 0;
        self.loaded = 0;
        self.loading_list = true;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let servers = match fetch_api() {
                Ok((b, note)) => {
                    if let Some(n) = note {
                        let _ = tx.send(Msg::Note(n));
                    }
                    parse(&b)
                }
                Err(e) => return drop(tx.send(Msg::ApiError(e.to_string()))),
            };
            let _ = tx.send(Msg::Total(servers.len()));
            // Stream entries so rows appear as the API list is loaded.
            for s in servers {
                let p = listed_info(&s);
                let _ = tx.send(Msg::Listed(s, p));
            }
        });
    }

    /// Row indices after country filter + sort.
    fn visible(&self) -> Vec<usize> {
        let mut v: Vec<usize> = (0..self.rows.len())
            .filter(|&i| self.country.as_ref().is_none_or(|c| &self.rows[i].0.country == c))
            .collect();
        let r = &self.rows;
        match self.sort {
            1 => v.sort_by_key(|&i| r[i].1.ms),
            2 => v.sort_by_key(|&i| std::cmp::Reverse(r[i].0.speed)),
            _ => v.sort_by_key(|&i| std::cmp::Reverse(r[i].0.score)),
        }
        v
    }

    fn selected(&self) -> Option<usize> {
        self.table.selected().and_then(|i| self.visible().get(i).copied())
    }

    fn countries(&self) -> Vec<String> {
        let mut c: Vec<String> = self.rows.iter().map(|r| r.0.country.clone()).collect();
        c.sort();
        c.dedup();
        c
    }

    fn handle(&mut self, msg: Msg) {
        match msg {
            // Don't clobber a live connection/error line with the cache notice.
            Msg::Note(n) => {
                if matches!(self.status, Status::Idle | Status::Info(_)) {
                    self.status = Status::Info(n)
                }
            }
            Msg::Total(n) => {
                self.total = n;
                if n == 0 {
                    self.loading_list = false;
                    self.status = Status::Error("API returned no servers".into());
                }
            }
            Msg::Listed(s, p) => {
                self.loaded += 1;
                self.rows.push((s, p));
                if self.loaded == self.total {
                    self.loading_list = false;
                    let _ = save_cache(&self.rows.iter().map(|(s, p)| (s.clone(), p.protos(s))).collect::<Vec<_>>());
                }
            }
            Msg::ApiError(e) => {
                self.loading_list = false;
                self.total = usize::MAX; // stop the spinner
                self.status = Status::Error(e);
            }
            Msg::Connected(Ok((c, proto)), host) => {
                self.status = Status::Info(format!("Connected to {host} via {proto}"));
                self.conn = Some((c, host, proto));
            }
            Msg::Connected(Err(e), host) => self.status = Status::Error(format!("{host}: {e}")),
            Msg::SeAlive(host, alive) => {
                self.checking = false;
                if !alive && self.conn.as_ref().is_some_and(|c| c.1 == host) {
                    self.dropped(host);
                }
            }
        }
    }

    /// VPN Gate tunnels die often. Left alone, the default route and DNS keep pointing into the dead
    /// tunnel and the whole box looks offline, so tear it down and say so.
    fn watchdog(&mut self) {
        let host = match &mut self.conn {
            Some((Conn::Ovpn(child), host, _)) => {
                if matches!(child.try_wait(), Ok(None)) {
                    return; // openvpn still running
                }
                host.clone()
            }
            Some((Conn::Se, host, _)) if !self.checking => {
                self.checking = true;
                let (tx, host) = (self.tx.clone(), host.clone());
                std::thread::spawn(move || drop(tx.send(Msg::SeAlive(host, se_established()))));
                return;
            }
            _ => return,
        };
        self.dropped(host);
    }

    fn dropped(&mut self, host: String) {
        disconnect(self.conn.take().map(|c| c.0));
        self.status = Status::Error(format!("{host}: tunnel dropped, back on normal internet"));
    }

    fn connect_selected(&mut self) {
        if matches!(self.status, Status::Connecting(_)) {
            return;
        }
        let Some(i) = self.selected() else { return };
        if let Some((c, _, _)) = self.conn.take() {
            disconnect(Some(c));
        }
        let (s, p) = &self.rows[i];
        let (s, protos, tx) = (s.clone(), p.protos(s), self.tx.clone());
        let want = (self.proto > 0).then_some(PROTOS[self.proto]);
        self.status = Status::Connecting(s.host.clone());
        std::thread::spawn(move || {
            let r = connect(&s, &protos, want);
            let _ = tx.send(Msg::Connected(r, s.host));
        });
    }

    fn main_loop(&mut self, term: &mut DefaultTerminal) -> Result<(), Box<dyn Error>> {
        loop {
            while let Ok(m) = self.rx.try_recv() {
                self.handle(m);
            }
            self.tick += 1;
            if self.tick % 30 == 0 {
                self.watchdog(); // ~every 3 s
            }
            term.draw(|f| self.draw(f))?;
            if !event::poll(Duration::from_millis(100))? {
                continue;
            }
            let Event::Key(k) = event::read()? else { continue };
            if k.kind != KeyEventKind::Press {
                continue; // Windows also reports key releases
            }
            let n = self.visible().len();
            let sel = self.table.selected().unwrap_or(0);
            match k.code {
                KeyCode::Char('q') | KeyCode::Esc => break,
                KeyCode::Down | KeyCode::Char('j') => self.table.select(Some((sel + 1).min(n.saturating_sub(1)))),
                KeyCode::Up | KeyCode::Char('k') => self.table.select(Some(sel.saturating_sub(1))),
                KeyCode::PageDown => self.table.select(Some((sel + 10).min(n.saturating_sub(1)))),
                KeyCode::PageUp => self.table.select(Some(sel.saturating_sub(10))),
                KeyCode::Home => self.table.select(Some(0)),
                KeyCode::End => self.table.select(Some(n.saturating_sub(1))),
                KeyCode::Enter => self.connect_selected(),
                KeyCode::Char('d') => {
                    if let Some((c, host, _)) = self.conn.take() {
                        disconnect(Some(c));
                        self.status = Status::Info(format!("Disconnected from {host}"));
                    }
                }
                KeyCode::Char('r') if !self.loading() || self.total == usize::MAX => self.refresh(),
                KeyCode::Char('c') => {
                    let cs = self.countries();
                    let pos = self.country.as_ref().and_then(|c| cs.iter().position(|x| x == c));
                    self.country = match pos {
                        None => cs.first().cloned(),
                        Some(p) => cs.get(p + 1).cloned(),
                    };
                    self.table.select(Some(0));
                }
                KeyCode::Char('s') => self.sort = (self.sort + 1) % SORTS.len(),
                KeyCode::Char('p') => self.proto = (self.proto + 1) % PROTOS.len(),
                _ => {}
            }
        }
        // ponytail: quitting drops the VPN like the official client; add a "keep connected" key if wanted.
        // Only our own connection: disconnect(None) tears down every managed tunnel, which would kill
        // another sevpn's session when this one never connected.
        if let Some((c, _, _)) = self.conn.take() {
            disconnect(Some(c));
        }
        Ok(())
    }

    // ---------- drawing ----------

    fn draw(&mut self, f: &mut Frame) {
        let [header, body, detail, footer] = Layout::vertical([Length(3), Min(6), Length(7), Length(1)]).areas(f.area());
        self.draw_header(f, header);
        self.draw_table(f, body);
        self.draw_detail(f, detail);
        self.draw_footer(f, footer);
    }

    fn draw_header(&self, f: &mut Frame, area: Rect) {
        let spin = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"][self.tick % 10];
        let state: Line = match (&self.conn, &self.status) {
            (_, Status::Connecting(h)) => Line::from(vec![Span::raw(format!("{spin} ")), Span::raw(format!("Connecting to {h}...")).yellow()]),
            (_, Status::Error(e)) => Line::from(vec![Span::raw("✖ ").red(), Span::raw(e.clone()).red()]),
            (Some((_, h, p)), _) => Line::from(vec![
                Span::raw("● ").green(),
                Span::raw("CONNECTED ").green().bold(),
                Span::raw(format!("{h} ")),
                Span::raw(format!("[{p}]")).fg(ACCENT),
            ]),
            (None, Status::Info(i)) => Line::from(vec![Span::raw("○ ").dark_gray(), Span::raw(i.clone()).dark_gray()]),
            (None, Status::Idle) => Line::from(vec![Span::raw("○ ").dark_gray(), Span::raw("Disconnected").dark_gray()]),
        };
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().fg(ACCENT))
            .title(Line::from(vec![Span::raw(" SEVPN ").bold().fg(Color::Black).bg(ACCENT), Span::raw(" VPN Gate client ").fg(ACCENT)]));
        let inner = block.inner(area);
        f.render_widget(block, area);

        let [left, right] = Layout::horizontal([Min(10), Length(34)]).areas(inner);
        f.render_widget(Paragraph::new(state), left);
        if self.loading() && self.total != usize::MAX {
            let ratio = if self.total == 0 { 0.0 } else { self.loaded as f64 / self.total as f64 };
            let label = if self.total == 0 { format!("{spin} fetching list") } else { format!("{spin} loading {}/{}", self.loaded, self.total) };
            f.render_widget(Gauge::default().ratio(ratio).label(label).gauge_style(Style::new().fg(ACCENT).bg(Color::DarkGray)), right);
        } else {
            f.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::raw(format!("{}", self.rows.len())).green().bold(),
                    Span::raw(format!(" / {} servers listed", self.total.min(9999))).dark_gray(),
                ]))
                .right_aligned(),
                right,
            );
        }
    }

    fn draw_table(&mut self, f: &mut Frame, area: Rect) {
        let connected = self.conn.as_ref().map(|c| c.1.clone());
        let vis = self.visible();
        let rows: Vec<Row> = vis
            .iter()
            .map(|&i| {
                let (s, p) = &self.rows[i];
                let ping = match p.ms {
                    0..=79 => Style::new().green(),
                    80..=199 => Style::new().yellow(),
                    _ => Style::new().red(),
                };
                let mark = if connected.as_deref() == Some(&s.host) { Span::raw("●").green() } else { Span::raw(" ") };
                Row::new(vec![
                    Cell::from(mark),
                    Cell::from(s.country.clone()).bold(),
                    Cell::from(s.host.clone()),
                    Cell::from(s.ip.clone()).dark_gray(),
                    Cell::from(Line::from(format!("{} ms", p.ms)).right_aligned()).style(ping),
                    Cell::from(Line::from(format!("{:.0}", s.speed as f64 / 1e6)).right_aligned()),
                    Cell::from(proto_badges(s, p)),
                ])
            })
            .collect();

        let title = Line::from(vec![
            Span::raw(" Servers ").bold(),
            Span::raw(format!("({}) ", vis.len())).dark_gray(),
            Span::raw("│ country ").dark_gray(),
            Span::raw(self.country.clone().unwrap_or("ALL".into())).fg(ACCENT),
            Span::raw(" │ sort ").dark_gray(),
            Span::raw(SORTS[self.sort]).fg(ACCENT),
            Span::raw(" │ protocol ").dark_gray(),
            Span::raw(PROTOS[self.proto]).fg(ACCENT),
            Span::raw(" "),
        ]);
        let table = Table::new(rows, [Length(1), Length(3), Length(18), Length(15), Length(7), Length(6), Min(20)])
            .header(
                Row::new(["", "CC", "HOST", "IP", "PING", "MBPS", "PROTOCOLS"])
                    .style(Style::new().fg(ACCENT).add_modifier(Modifier::BOLD))
                    .bottom_margin(0),
            )
            .block(Block::bordered().border_type(BorderType::Rounded).title(title))
            .row_highlight_style(Style::new().bg(Color::Rgb(40, 50, 70)).add_modifier(Modifier::BOLD))
            .highlight_symbol("▶ ");
        if self.table.selected().is_some_and(|s| s >= vis.len()) {
            self.table.select(Some(vis.len().saturating_sub(1)));
        }
        f.render_stateful_widget(table, area, &mut self.table);
    }

    fn draw_detail(&self, f: &mut Frame, area: Rect) {
        let block = Block::bordered().border_type(BorderType::Rounded).title(" Details ".bold());
        let Some(i) = self.selected() else {
            let msg = if self.loading() { "Loading server list..." } else { "No server selected" };
            return f.render_widget(Paragraph::new(msg.dark_gray()).block(block), area);
        };
        let (s, p) = &self.rows[i];
        let kv = |k: &str, v: String| Line::from(vec![Span::raw(format!("{k:<10}")).dark_gray(), Span::raw(v)]);
        let mut protos = Line::from(Span::raw(format!("{:<10}", "Protocols")).dark_gray());
        protos.spans.extend(proto_badges(s, p).spans);
        let lines = vec![
            kv("Host", format!("{}.opengw.net", s.host)),
            kv("Address", format!("{}  (TCP {}{})", s.ip, s.tcp, if s.udp > 0 { format!(", UDP {}", s.udp) } else { String::new() })),
            kv("Speed", format!("{:.1} Mbps   score {}   API ping {} ms", s.speed as f64 / 1e6, s.score, p.ms)),
            protos,
            kv("Login", "vpn / vpn".into()),
        ];
        f.render_widget(Paragraph::new(lines).block(block), area);
    }

    fn draw_footer(&self, f: &mut Frame, area: Rect) {
        let keys = [("↑↓", "select"), ("Enter", "connect"), ("d", "disconnect"), ("p", "protocol"), ("c", "country"), ("s", "sort"), ("r", "refresh"), ("q", "quit")];
        let spans: Vec<Span> = keys
            .iter()
            .flat_map(|(k, v)| [Span::raw(format!(" {k} ")).fg(Color::Black).bg(ACCENT), Span::raw(format!(" {v}  ")).dark_gray()])
            .collect();
        f.render_widget(Paragraph::new(Line::from(spans)), area);
    }
}

fn proto_badges(s: &Server, p: &ServerInfo) -> Line<'static> {
    let mut v = vec![];
    // Grey = server speaks it, but the client for it isn't installed here.
    let (se_ok, ovpn_ok) = (vpncmd_bin().is_some(), ovpn_available());
    let mut badge = |on: bool, text: String, c: Color, usable: bool| {
        if on {
            v.push(Span::raw(format!(" {text} ")).fg(Color::Black).bg(if usable { c } else { Color::DarkGray }));
            v.push(Span::raw(" "));
        }
    };
    badge(p.se, "SE-VPN".into(), Color::Green, se_ok);
    badge(p.ovpn_tcp, format!("OVPN TCP {}", s.tcp), Color::Yellow, ovpn_ok);
    badge(p.ovpn_udp, format!("OVPN UDP {}", s.udp), Color::Magenta, ovpn_ok);
    Line::from(v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{backend::TestBackend, Terminal};

    #[test]
    fn renders_without_panic() {
        let (tx, rx) = channel();
        let s = Server { host: "public-vpn-90".into(), ip: "219.100.37.55".into(), country: "JP".into(), score: 9, speed: 133_000_000, ping_ms: 42, tcp: 443, udp: 0 };
        let p = ServerInfo { ms: 42, se: true, ovpn_tcp: true, ovpn_udp: false };
        let mut app = App { rows: vec![(s, p)], total: 100, loaded: 100, loading_list: false, table: TableState::default().with_selected(0), country: None, sort: 0, proto: 0, conn: None, status: Status::Idle, tx, rx, tick: 0, checking: false };
        let mut t = Terminal::new(TestBackend::new(110, 22)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        let buf = t.backend().buffer();
        let text: String = (0..buf.area.height).map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect::<String>() + "\n").collect();
        println!("{text}");
        assert!(text.contains("public-vpn-90") && text.contains("SE-VPN") && text.contains("1 / 100 servers listed"));
    }
}
