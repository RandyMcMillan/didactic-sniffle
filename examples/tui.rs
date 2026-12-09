//! The ratzilla dashboard: a terminal view of the pool's live mempool,
//! laid out like the web dashboard and colored like mempool.space.
//!
//! Boots an in-process kubo FFI node (mDNS on, so it finds the mesh on
//! the LAN), subscribes to the chain-scoped mempool topic, and renders
//! the classified feed: every transaction badged by kind (anchor,
//! coinjoin, consolidation, payment, sweep, OP_RETURN — classified
//! server-side by sidecars::classify_tx), with a mempool.space-style
//! detail pane for the selected transaction: the in/out flow, the
//! outputs, and every OP_RETURN decoded (the audit anchor's window +
//! digests, the miner memos, the per-block tip report).
//!
//! Run it next to a orchestrator:
//!
//! cargo run --example tui -- signet
//!
//! Keys: ↑/↓ or j/k select · q/Esc quit.

use std::sync::mpsc::channel;
use std::time::Duration;

use crossterm::event::{self, Event, KeyCode};
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen,
    LeaveAlternateScreen,
};
use crossterm::ExecutableCommand;
use gnostr_pool_ffi::{self, Node};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Paragraph};
use ratatui::Terminal;
use std::io::stdout;

const KIND_LABELS: [(&str, &str, Color); 7] = [
    ("anchor", "anchor", Color::Yellow),
    ("coinjoin", "coinjoin", Color::Magenta),
    ("consolidation", "consol", Color::Blue),
    ("payment", "pay", Color::Green),
    ("sweep", "sweep", Color::Cyan),
    ("opreturn", "opret", Color::LightYellow),
    ("other", "tx", Color::Gray),
];

fn kind_style(kind: &str) -> (&'static str, Color) {
    KIND_LABELS
        .iter()
        .find(|(k, _, _)| *k == kind)
        .map(|(_, l, c)| (*l, *c))
        .unwrap_or(("tx", Color::Gray))
}

/// The mempool feed entry — the JSON shape sidecars::start_mempool_feed
/// publishes on the mempool topic.
#[derive(Default, Clone)]
struct Tx {
    txid: String,
    vsize: u64,
    fee: f64,
    kind: String,
    vin: usize,
    vout: usize,
    ops: Vec<String>,
}

/// One decoded OP_RETURN line for the detail pane.
fn decode_op(hex: &str) -> Vec<String> {
    let mut out = Vec::new();
    let push = hex.strip_prefix("6a").unwrap_or("");
    if hex.starts_with("6a08") && push.len() >= 160 {
        out.push(format!(
            "anchor window {} scores {} split {}",
            u64::from_str_radix(&push[..16], 16).unwrap_or(0),
            &push[16..80],
            &push[80..144]
        ));
    } else if push.len() >= 128 {
        out.push(format!("tip {}", &push[..64]));
        let memo: String = (64..push.len() - 1)
            .step_by(2)
            .filter_map(|i| u8::from_str_radix(&push[i..i + 2], 16).ok())
            .filter(|b| (32..127).contains(b))
            .map(|b| b as char)
            .collect();
        if !memo.is_empty() {
            out.push(format!("\u{201C}{memo}\u{201D}"));
        }
    } else {
        let text: String = (0..push.len() - 1)
            .step_by(2)
            .filter_map(|i| u8::from_str_radix(&push[i..i + 2], 16).ok())
            .map(|b| {
                if (32..127).contains(&b) {
                    b as char
                } else {
                    '.'
                }
            })
            .collect();
        out.push(format!("data {text}"));
    }
    out
}

fn main() -> std::io::Result<()> {
    let chain = std::env::args().nth(1).unwrap_or_else(|| "signet".into());
    let topic = format!("gnostr-pool/mempool/v1/{chain}");

    enable_raw_mode()?;
    stdout().execute(EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout());
    let mut terminal = Terminal::new(backend)?;

    let dir = std::env::temp_dir().join(format!("gnostr-pool-tui-{chain}"));
    let _ = std::fs::remove_dir_all(&dir);
    let repo = dir.to_string_lossy().to_string();
    let _ = gnostr_pool_ffi::init_repo(&repo);
    let node = Node::start(&repo, true).ok();
    let (tx_send, tx_recv) = channel::<(Vec<Tx>, u64, u64, u64)>();
    let status = match &node {
        Some(n) => format!("node {}", n.peer_id().unwrap_or_default()),
        None => "node failed to start — is the FFI built?".to_string(),
    };

    // Feed thread: subscribe once (dropping the handle unsubscribes),
    // blocking next() → parse → channel. mDNS is on in the default
    // repo config: the mesh finds us.
    if let Some(n) = node {
        let sub = n.pubsub_subscribe(&topic);
        std::thread::spawn(move || {
            let Ok(sub) = sub else { return };
            loop {
                match sub.next(Duration::from_secs(1)) {
                    Ok(Some(msg)) => {
                        let Ok(v) = serde_json::from_slice::<serde_json::Value>(
                            &msg.data,
                        ) else {
                            continue;
                        };
                        if v["type"].as_str() != Some("mempool") {
                            continue;
                        }
                        let height = v["height"].as_u64().unwrap_or(0);
                        let size = v["size"].as_u64().unwrap_or(0);
                        let bytes = v["bytes"].as_u64().unwrap_or(0);
                        let txs: Vec<Tx> = v["txs"]
                            .as_array()
                            .map(|a| {
                                a.iter()
                                    .map(|t| Tx {
                                        txid: t["txid"]
                                            .as_str()
                                            .unwrap_or("")
                                            .into(),
                                        vsize: t["vsize"].as_u64().unwrap_or(0),
                                        fee: t["fee"].as_f64().unwrap_or(0.0),
                                        kind: t["kind"]
                                            .as_str()
                                            .unwrap_or("other")
                                            .into(),
                                        vin: t["vin"].as_u64().unwrap_or(0)
                                            as usize,
                                        vout: t["vout"].as_u64().unwrap_or(0)
                                            as usize,
                                        ops: t["ops"]
                                            .as_array()
                                            .map(|o| {
                                                o.iter()
                                                    .filter_map(|x| {
                                                        x.as_str()
                                                            .map(String::from)
                                                    })
                                                    .collect()
                                            })
                                            .unwrap_or_default(),
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        let _ = tx_send.send((txs, height, size, bytes));
                    }
                    Ok(None) => continue,
                    Err(_) => return,
                }
            }
        });
    }

    let mut txs: Vec<Tx> = Vec::new();
    let mut sel: usize = 0;
    let mut height = 0u64;
    let mut pool_size = 0u64;
    let mut pool_bytes = 0u64;

    loop {
        // Drain any feed updates.
        while let Ok((batch, h, n, b)) = tx_recv.try_recv() {
            txs = batch;
            height = h;
            pool_size = n;
            pool_bytes = b;
            if sel >= txs.len() {
                sel = txs.len().saturating_sub(1);
            }
        }

        terminal.draw(|f| {
            let root = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Length(3),
                    Constraint::Min(8),
                    Constraint::Length(3),
                ])
                .split(f.area());
            let body = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Percentage(58), Constraint::Percentage(42)])
                .split(root[1]);

            let head = Paragraph::new(Line::from(vec![
                Span::styled(
                    " gnostr-pool ",
                    Style::default()
                        .fg(Color::Black)
                        .bg(Color::White)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(format!(
                    "  chain {chain} · height {height} · mempool {pool_size} tx / {} kB",
                    pool_bytes / 1000
                )),
            ]))
            .block(Block::default().borders(Borders::ALL).title(status.clone()));
            f.render_widget(head, root[0]);

            // Left: the live list, newest first, kind badges colored.
            let items: Vec<ListItem> = txs
                .iter()
                .map(|t| {
                    let (label, color) = kind_style(&t.kind);
                    ListItem::new(Line::from(vec![
                        Span::styled(
                            format!("{label:>11} "),
                            Style::default().fg(color),
                        ),
                        Span::raw(format!(
                            "{}  {}→{}  ",
                            &t.txid.chars().take(10).collect::<String>(),
                            t.vin,
                            t.vout
                        )),
                        Span::styled(
                            if t.fee == 0.0 { "0 fee".into() } else { format!("{} fee", t.fee) },
                            Style::default().fg(Color::DarkGray),
                        ),
                    ]))
                })
                .collect();
            let mut state = ListState::default();
            state.select(if txs.is_empty() { None } else { Some(sel) });
            let list = List::new(items)
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .title(format!("Live Mempool ({})", txs.len())),
                )
                .highlight_style(
                    Style::default().add_modifier(Modifier::REVERSED),
                );
            f.render_stateful_widget(list, body[0], &mut state);

            // Right: the selected transaction's detail.
            let detail = txs.get(sel).map(|t| {
                let (label, color) = kind_style(&t.kind);
                let mut lines = vec![
                    Line::from(Span::styled(
                        label.to_string(),
                        Style::default().fg(color).add_modifier(Modifier::BOLD),
                    )),
                    Line::from(t.txid.clone()),
                    Line::from(format!(
                        "{} vin · {} vout · {} vB · fee {} BTC{}",
                        t.vin,
                        t.vout,
                        t.vsize,
                        t.fee,
                        if t.fee == 0.0 { " (pool-mined)" } else { "" },
                    )),
                    Line::from(""),
                ];
                for op in &t.ops {
                    for l in decode_op(op) {
                        lines.push(Line::from(Span::styled(
                            l,
                            Style::default().fg(Color::LightCyan),
                        )));
                    }
                }
                lines
            });
            let detail = Paragraph::new(detail.unwrap_or_else(|| {
                vec![Line::from("select a transaction")]
            }))
            .block(Block::default().borders(Borders::ALL).title("Transaction"));
            f.render_widget(detail, body[1]);

            let foot = Paragraph::new(format!(
                "topic {topic} · ↑/↓ j/k select · q quit"
            ))
            .block(Block::default().borders(Borders::ALL));
            f.render_widget(foot, root[2]);
        })?;

        if event::poll(Duration::from_millis(200))? {
            if let Event::Key(key) = event::read()? {
                match key.code {
                    KeyCode::Char('q') | KeyCode::Esc => break,
                    KeyCode::Up | KeyCode::Char('k') => {
                        sel = sel.saturating_sub(1)
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        if sel + 1 < txs.len() {
                            sel += 1;
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    disable_raw_mode()?;
    stdout().execute(LeaveAlternateScreen)?;
    Ok(())
}
