//! Application entry point: assembles the Win32 shell with the query thread.
//!
//! Skeleton pass: the query thread is a placeholder that will delegate to
//! `dict-core` / `jp-tokenizer` / `entry-render` in the next pass. Event
//! routing, lifetimes and the UI-thread-only contract are already in place.

use crossbeam_channel::{Receiver, Sender, unbounded};
use windows_sys::Win32::UI::WindowsAndMessaging::{SetTimer, WM_TIMER};
use win_shell::{EventSink, Shell, ShellEvent};

const TIMER_ID: usize = 1;
const TIMER_MS: u32 = 30;

#[derive(Debug)]
struct QueryRequest {
    id: u64,
    text: String,
}

#[derive(Debug)]
struct QueryResult {
    id: u64,
    html: Option<String>,
}

struct AppSink {
    query_tx: Sender<QueryRequest>,
    result_rx: Receiver<QueryResult>,
    next_id: u64,
    latest_id: u64,
    theme: win_shell::Theme,
}

impl AppSink {
    fn submit(&mut self, text: String) {
        self.next_id += 1;
        self.latest_id = self.next_id;
        let _ = self.query_tx.send(QueryRequest { id: self.next_id, text });
    }

    /// Drain completed queries on the UI thread. Stale results are dropped by id.
    fn poll_results(&mut self) {
        while let Ok(result) = self.result_rx.try_recv() {
            if result.id != self.latest_id {
                continue;
            }
            match result.html {
                Some(html) => tracing::debug!(len = html.len(), "query result ready"),
                None => tracing::debug!("no entry found"),
            }
            // TODO(next pass): hand the HTML to ul-host for rendering.
        }
    }
}

impl EventSink for AppSink {
    fn on_event(&mut self, event: ShellEvent) {
        match event {
            ShellEvent::DoubleCopy { text, cursor } => {
                tracing::debug!(?cursor, "double Ctrl+C");
                self.submit(text);
            }
            ShellEvent::Shown { .. } => tracing::debug!("popup shown"),
            ShellEvent::Hidden => {
                // Invalidate in-flight queries by advancing the id.
                self.latest_id = 0;
            }
            ShellEvent::Interactive => tracing::debug!("popup interactive"),
            ShellEvent::ToggleDrawer => tracing::debug!("toggle drawer"),
            ShellEvent::Topbar(action) => tracing::debug!(?action, "top bar action"),
            ShellEvent::TopbarWheel { delta } => tracing::debug!(delta, "switch dictionary source"),
            ShellEvent::TopbarDrag { dx } => tracing::debug!(dx, "drag dictionary capsule"),
            ShellEvent::Mouse { msg, .. } => tracing::trace!(msg, "mouse event"),
            ShellEvent::DpiChanged { dpi } => tracing::debug!(dpi, "dpi changed"),
            ShellEvent::Repaint { hdc } => {
                if !hdc.is_null() {
                    // TODO(next pass): ul-host paints the CPU surface into this DC.
                    win_shell_topbar_placeholder(hdc);
                }
            }
            ShellEvent::ThemeChanged => {
                self.theme = if self.theme.is_dark() {
                    win_shell::Theme::Light
                } else {
                    win_shell::Theme::Dark
                };
                tracing::debug!(?self.theme, "theme changed");
            }
            ShellEvent::TraySettings => tracing::debug!("open settings"),
            ShellEvent::TrayExit => tracing::debug!("exit"),
            ShellEvent::DictToggle { index } => tracing::debug!(index, "toggle dictionary"),
        }
    }

    fn on_host_message(&mut self, msg: u32, _wparam: usize, _lparam: isize) -> bool {
        if msg == WM_TIMER {
            self.poll_results();
            return true;
        }
        false
    }
}

/// Placeholder until `ul-host` owns the paint path.
fn win_shell_topbar_placeholder(_hdc: windows_sys::Win32::Graphics::Gdi::HDC) {}

fn query_thread(rx: Receiver<QueryRequest>, tx: Sender<QueryResult>) {
    while let Ok(req) = rx.recv() {
        tracing::debug!(id = req.id, text = %req.text, "query dispatched");
        // TODO(next pass): dict-core lookup + jp-tokenizer + entry-render.
        let _ = tx.send(QueryResult { id: req.id, html: None });
    }
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .init();

    let (request_tx, request_rx) = unbounded::<QueryRequest>();
    let (result_tx, result_rx) = unbounded::<QueryResult>();
    std::thread::spawn(move || query_thread(request_rx, result_tx));

    let sink = AppSink {
        query_tx: request_tx,
        result_rx,
        next_id: 0,
        latest_id: 0,
        theme: win_shell::Theme::Light,
    };
    let mut shell = Shell::new(Box::new(sink))?;
    unsafe {
        SetTimer(shell.host(), TIMER_ID, TIMER_MS, None);
    }
    shell.run()?;
    Ok(())
}
