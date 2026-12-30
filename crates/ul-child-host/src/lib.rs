//! Out-of-process Ultralight host.
//!
//! The UI process (the normal `easydict-win` process) spawns a dedicated
//! renderer child using `--ul-renderer-child`. The child owns exactly one
//! Ultralight Renderer/View and its own embedded Win32 child window; when the
//! host is dropped the whole child process is terminated, so the OS reclaims
//! every Renderer allocation and thread at once.
//!
//! The two processes speak a small length-prefixed framing protocol over
//! stdin/stdout pipes. All blocking pipe I/O runs on dedicated broker threads;
//! the UI thread only enqueues frames and never waits on the child.

use std::collections::HashMap;
use std::ffi::c_void;
use std::fs::OpenOptions;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crossbeam_channel::{unbounded, Receiver, Sender};
use serde::{Deserialize, Serialize};
use windows_sys::Win32::Foundation::{CloseHandle, HINSTANCE, HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::{GetCurrentProcessId, CREATE_NO_WINDOW};
use windows_sys::Win32::UI::HiDpi::SetProcessDpiAwarenessContext;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, SetFocus};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const FRAME_CMD: u8 = 1;
const FRAME_EVENT: u8 = 2;
const FRAME_RES_REQ: u8 = 3;
const FRAME_RES_RESP: u8 = 4;
const MAX_FRAME_LEN: u32 = 64 * 1024 * 1024;
const TIMER_FRAME: usize = 1;
const FRAME_INTERVAL_MS: u32 = 16;
const GWLP_USERDATA: i32 = -21;
const WM_APP_WAKE: u32 = 0x8000 + 1;
const WM_APP_PARENT_GONE: u32 = 0x8000 + 2;
const CHILD_CLASS: &str = "EasyDictUlChild";
const PER_MONITOR_AWARE_V2: *mut c_void = -4isize as *mut c_void;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("io error: {0}")]
    Io(#[from] io::Error),
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("ultralight error: {0}")]
    Ul(#[from] ul_host::Error),
    #[error("win32 operation failed: {0}")]
    Win32(&'static str),
}

pub type Result<T> = std::result::Result<T, Error>;

/// Backing store for virtual `file:///` requests, served by the UI process
/// over the broker pipe.
pub trait ResourceBacking: Send + Sync {
    fn read(&self, path: &str) -> Option<Vec<u8>>;
}

pub struct HostConfig {
    pub parent_hwnd: isize,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub device_scale: f64,
    pub sdk_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub log_path: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Cmd {
    Hello {
        parent_hwnd: u64,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        device_scale: f64,
        sdk_dir: String,
        cache_dir: String,
        log_path: String,
    },
    Geometry {
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        device_scale: f64,
    },
    LoadHtml {
        html: String,
        url: String,
    },
    SetVisible {
        visible: bool,
    },
    Focus,
    Unfocus,
    Purge,
    MemoryUsage,
    Shutdown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Event {
    Ready { version: String, pid: u32, hwnd: u64 },
    Url { url: String },
    Sound { path: String },
    Selection { text: String },
    MemoryUsage { report: String },
    Error { message: String },
}

#[derive(Debug, Serialize, Deserialize)]
struct ResourceRequest {
    id: u64,
    path: String,
}

#[derive(Debug, Clone, PartialEq)]
struct Geometry {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    device_scale: f64,
}

static URL_TX: OnceLock<Mutex<Sender<String>>> = OnceLock::new();
static SOUND_TX: OnceLock<Mutex<Sender<String>>> = OnceLock::new();
static SELECTION_TX: OnceLock<Mutex<Sender<String>>> = OnceLock::new();
static WAKE_HOOK: OnceLock<fn()> = OnceLock::new();

pub fn set_wake_hook(hook: fn()) {
    let _ = WAKE_HOOK.set(hook);
}

fn notify_wake() {
    if let Some(hook) = WAKE_HOOK.get() {
        hook();
    }
}

fn publish(slot: &OnceLock<Mutex<Sender<String>>>) -> Receiver<String> {
    let (tx, rx) = unbounded();
    if let Some(existing) = slot.get() {
        if let Ok(mut guard) = existing.lock() {
            *guard = tx.clone();
        }
        // Preserve the sender if another receiver previously replaced it.
        let _ = tx;
    } else {
        let _ = slot.set(Mutex::new(tx));
    }
    rx
}

fn emit(slot: &OnceLock<Mutex<Sender<String>>>, value: String) {
    if let Some(tx) = slot.get().and_then(|s| s.lock().ok()) {
        let _ = tx.try_send(value);
    }
    notify_wake();
}

pub fn subscribe_urls() -> Receiver<String> {
    publish(&URL_TX)
}

pub fn subscribe_sounds() -> Receiver<String> {
    publish(&SOUND_TX)
}

pub fn subscribe_selections() -> Receiver<String> {
    publish(&SELECTION_TX)
}

fn write_frame<W: Write>(w: &mut W, kind: u8, payload: &[u8]) -> io::Result<()> {
    if payload.len() > MAX_FRAME_LEN as usize {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "frame too large"));
    }
    w.write_all(&[kind])?;
    w.write_all(&(payload.len() as u32).to_le_bytes())?;
    w.write_all(payload)?;
    w.flush()
}

fn read_frame<R: Read>(r: &mut R) -> io::Result<(u8, Vec<u8>)> {
    let mut kind = [0u8; 1];
    r.read_exact(&mut kind)?;
    let mut len = [0u8; 4];
    r.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len);
    if len > MAX_FRAME_LEN {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "frame too large"));
    }
    let mut payload = vec![0u8; len as usize];
    r.read_exact(&mut payload)?;
    Ok((kind[0], payload))
}

fn create_kill_on_close_job() -> HANDLE {
    unsafe {
        let job = CreateJobObjectW(ptr::null_mut(), ptr::null());
        if job.is_null() {
            return ptr::null_mut();
        }
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok = SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const c_void,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        if ok == 0 {
            CloseHandle(job);
            return ptr::null_mut();
        }
        job
    }
}

/// UI-process proxy. Dropping this terminates the renderer child process.
pub struct Host {
    child: Option<Child>,
    job: isize,
    out_tx: Option<Sender<(u8, Vec<u8>)>>,
    threads: Vec<JoinHandle<()>>,
    alive: Arc<AtomicBool>,
    child_pid: u32,
    geometry: Geometry,
    sent_geometry: Option<Geometry>,
    visible: bool,
    last_memory: Arc<Mutex<String>>,
}

impl Host {
    pub fn new(config: HostConfig, backing: Arc<dyn ResourceBacking>) -> Result<Self> {
        let exe = std::env::current_exe()?;
        let mut cmd = Command::new(exe);
        cmd.arg("--ul-renderer-child")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);
        let mut child = cmd.spawn()?;
        let pid = child.id();
        let job = create_kill_on_close_job();
        if !job.is_null() {
            let assigned = unsafe {
                AssignProcessToJobObject(job, child.as_raw_handle() as HANDLE)
            };
            if assigned == 0 {
                tracing::warn!(pid, last_error = unsafe { windows_sys::Win32::Foundation::GetLastError() }, "AssignProcessToJobObject failed");
            }
        } else {
            tracing::warn!(pid, "CreateJobObjectW failed; relying on pipe EOF for child cleanup");
        }

        let stdin = child.stdin.take().ok_or_else(|| Error::Protocol("missing child stdin".into()))?;
        let stdout = child.stdout.take().ok_or_else(|| Error::Protocol("missing child stdout".into()))?;
        let (out_tx, out_rx) = unbounded::<(u8, Vec<u8>)>();
        let alive = Arc::new(AtomicBool::new(true));
        let last_memory = Arc::new(Mutex::new(String::new()));

        let writer = thread::Builder::new()
            .name("ul-child-writer".into())
            .spawn(move || {
                let mut stdin = BufWriter::new(stdin);
                while let Ok((kind, payload)) = out_rx.recv() {
                    if let Err(e) = write_frame(&mut stdin, kind, &payload) {
                        tracing::debug!(%e, "UL child pipe write failed");
                        break;
                    }
                }
            })?;

        let writer_tx = out_tx.clone();
        let alive_reader = Arc::clone(&alive);
        let memory_reader = Arc::clone(&last_memory);
        let reader = thread::Builder::new()
            .name("ul-child-reader".into())
            .spawn(move || {
                let mut stdout = BufReader::new(stdout);
                loop {
                    match read_frame(&mut stdout) {
                        Ok((FRAME_EVENT, payload)) => {
                            match serde_json::from_slice::<Event>(&payload) {
                                Ok(Event::Ready { version, pid, hwnd }) => {
                                    tracing::info!(version, pid, hwnd, "UL renderer child ready");
                                }
                                Ok(Event::Url { url }) => emit(&URL_TX, url),
                                Ok(Event::Sound { path }) => emit(&SOUND_TX, path),
                                Ok(Event::Selection { text }) => emit(&SELECTION_TX, text),
                                Ok(Event::MemoryUsage { report }) => {
                                    if let Ok(mut guard) = memory_reader.lock() {
                                        *guard = report;
                                    }
                                }
                                Ok(Event::Error { message }) => {
                                    tracing::error!(%message, "UL renderer child error");
                                }
                                Err(e) => tracing::warn!(%e, "bad UL child event"),
                            }
                        }
                        Ok((FRAME_RES_REQ, payload)) => {
                            let request = match serde_json::from_slice::<ResourceRequest>(&payload) {
                                Ok(r) => r,
                                Err(e) => {
                                    tracing::warn!(%e, "bad UL resource request");
                                    continue;
                                }
                            };
                            let bytes = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                backing.read(&request.path)
                            })).unwrap_or(None);
                            let mut resp = Vec::with_capacity(9 + bytes.as_ref().map_or(0, Vec::len));
                            resp.extend_from_slice(&request.id.to_le_bytes());
                            match bytes {
                                Some(data) => {
                                    resp.push(1);
                                    resp.extend_from_slice(&data);
                                }
                                None => resp.push(0),
                            }
                            let _ = writer_tx.send((FRAME_RES_RESP, resp));
                        }
                        Ok((kind, _)) => tracing::debug!(kind, "ignoring unexpected UL child frame"),
                        Err(e) => {
                            tracing::info!(%e, "UL renderer child disconnected");
                            break;
                        }
                    }
                }
                alive_reader.store(false, Ordering::SeqCst);
            })?;

        let geometry = Geometry {
            x: config.x,
            y: config.y,
            width: config.width,
            height: config.height,
            device_scale: config.device_scale,
        };
        let hello = Cmd::Hello {
            parent_hwnd: config.parent_hwnd as u64,
            x: config.x,
            y: config.y,
            width: config.width,
            height: config.height,
            device_scale: config.device_scale,
            sdk_dir: config.sdk_dir.to_string_lossy().into_owned(),
            cache_dir: config.cache_dir.to_string_lossy().into_owned(),
            log_path: config.log_path.to_string_lossy().into_owned(),
        };
        let payload = serde_json::to_vec(&hello)?;
        let _ = out_tx.send((FRAME_CMD, payload));

        tracing::info!(pid, "spawned UL renderer child");
        Ok(Self {
            child: Some(child),
            job: job as isize,
            out_tx: Some(out_tx),
            threads: vec![reader, writer],
            alive,
            child_pid: pid,
            geometry: geometry.clone(),
            sent_geometry: Some(geometry),
            visible: false,
            last_memory,
        })
    }

    pub fn child_pid(&self) -> u32 {
        self.child_pid
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    fn send(&self, cmd: Cmd) -> bool {
        if !self.is_alive() {
            return false;
        }
        let Some(tx) = self.out_tx.as_ref() else { return false; };
        match serde_json::to_vec(&cmd) {
            Ok(payload) => tx.send((FRAME_CMD, payload)).is_ok(),
            Err(e) => {
                tracing::warn!(%e, "failed to serialize UL child command");
                false
            }
        }
    }

    fn send_geometry_if_changed(&mut self) {
        if self.sent_geometry.as_ref() == Some(&self.geometry) {
            return;
        }
        self.sent_geometry = Some(self.geometry.clone());
        let g = &self.geometry;
        let _ = self.send(Cmd::Geometry {
            x: g.x,
            y: g.y,
            width: g.width,
            height: g.height,
            device_scale: g.device_scale,
        });
    }

    pub fn resize(&mut self, width: u32, height: u32, device_scale: f64) {
        self.geometry.width = width;
        self.geometry.height = height;
        self.geometry.device_scale = device_scale;
        self.send_geometry_if_changed();
    }

    pub fn set_viewport_top(&mut self, top: i32) {
        self.geometry.y = top;
        self.send_geometry_if_changed();
    }

    pub fn set_viewport_left(&mut self, left: i32) {
        self.geometry.x = left;
        self.send_geometry_if_changed();
    }

    pub fn load_html_with_url(&mut self, html: &str, url: &str) {
        let _ = self.send(Cmd::LoadHtml {
            html: html.to_string(),
            url: url.to_string(),
        });
    }

    pub fn set_visible(&mut self, visible: bool) {
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        let _ = self.send(Cmd::SetVisible { visible });
    }

    pub fn focus(&mut self) {
        let _ = self.send(Cmd::Focus);
    }

    pub fn unfocus(&mut self) {
        let _ = self.send(Cmd::Unfocus);
    }

    pub fn purge_memory(&mut self) {
        let _ = self.send(Cmd::Purge);
    }

    pub fn memory_usage(&self) -> String {
        self.last_memory.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn update(&mut self) {}
    pub fn refresh_display(&mut self) {}
    pub fn render(&mut self) {}
    pub fn needs_paint(&self) -> bool {
        false
    }
    pub fn has_dirty(&self) -> bool {
        false
    }
    pub fn is_loading(&self) -> bool {
        false
    }
    pub fn on_win32_message(&mut self, _msg: u32, _wparam: usize, _lparam: isize) {}
    pub fn paint(&mut self, _hdc: windows_sys::Win32::Graphics::Gdi::HDC) {}
}

impl Drop for Host {
    fn drop(&mut self) {
        tracing::info!(pid = self.child_pid, "terminating UL renderer child");
        if self.job != 0 {
            unsafe {
                TerminateJobObject(self.job as HANDLE, 1);
            }
        } else if let Some(child) = self.child.as_mut() {
            let _ = child.kill();
        }
        if let Some(mut child) = self.child.take() {
            let _ = child.wait();
        }
        self.out_tx.take();
        for handle in self.threads.drain(..) {
            let _ = handle.join();
        }
        if self.job != 0 {
            unsafe {
                CloseHandle(self.job as HANDLE);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Renderer child process
// ---------------------------------------------------------------------------

struct RemoteClient {
    out: Arc<Mutex<BufWriter<io::Stdout>>>,
    pending: Arc<Mutex<HashMap<u64, Sender<Option<Vec<u8>>>>>>,
    next_id: AtomicU64,
}

impl RemoteClient {
    fn request(&self, path: &str) -> Option<Vec<u8>> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = unbounded();
        if let Ok(mut pending) = self.pending.lock() {
            pending.insert(id, tx);
        } else {
            return None;
        }
        let payload = match serde_json::to_vec(&ResourceRequest {
            id,
            path: path.to_string(),
        }) {
            Ok(p) => p,
            Err(_) => {
                if let Ok(mut pending) = self.pending.lock() {
                    pending.remove(&id);
                }
                return None;
            }
        };
        let write_ok = if let Ok(mut out) = self.out.lock() {
            write_frame(&mut *out, FRAME_RES_REQ, &payload).is_ok()
        } else {
            false
        };
        if !write_ok {
            if let Ok(mut pending) = self.pending.lock() {
                pending.remove(&id);
            }
            return None;
        }
        match rx.recv_timeout(Duration::from_secs(30)) {
            Ok(value) => value,
            Err(_) => {
                if let Ok(mut pending) = self.pending.lock() {
                    pending.remove(&id);
                }
                tracing::warn!(%path, "UL resource request timed out");
                None
            }
        }
    }
}

impl ResourceBacking for RemoteClient {
    fn read(&self, path: &str) -> Option<Vec<u8>> {
        // SDK resources live beside the SDK DLL and are read locally by
        // ul-host; only virtual dictionary resources cross the pipe.
        if path.starts_with("resources/") {
            return None;
        }
        self.request(path)
    }
}

impl ul_host::ResourceBacking for RemoteClient {
    fn exists(&self, _path: &str) -> bool {
        false
    }

    fn read(&self, path: &str) -> Option<Vec<u8>> {
        <Self as ResourceBacking>::read(self, path)
    }
}

struct ChildState {
    host: ul_host::UlHost,
    cmds: Receiver<Cmd>,
    hwnd: HWND,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    device_scale: f64,
    visible: bool,
    timer_running: bool,
}

fn wide(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

unsafe fn state_ptr(hwnd: HWND) -> *mut ChildState {
    unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ChildState }
}

fn apply_geometry(st: &mut ChildState) {
    unsafe {
        SetWindowPos(
            st.hwnd,
            HWND_TOP,
            st.x,
            st.y,
            st.width as i32,
            st.height as i32,
            SWP_NOACTIVATE,
        );
    }
}

fn start_frame_timer(st: &mut ChildState) {
    if !st.timer_running {
        unsafe {
            SetTimer(st.hwnd, TIMER_FRAME, FRAME_INTERVAL_MS, None);
        }
        st.timer_running = true;
    }
}

fn stop_frame_timer(st: &mut ChildState) {
    if st.timer_running {
        unsafe {
            KillTimer(st.hwnd, TIMER_FRAME);
        }
        st.timer_running = false;
    }
}

fn render_now(st: &mut ChildState) {
    st.host.update();
    st.host.refresh_display();
    if st.host.needs_paint() || st.host.has_dirty() {
        st.host.render();
        unsafe {
            InvalidateRect(st.hwnd, ptr::null(), 0);
        }
    }
}

fn process_cmd(st: &mut ChildState, cmd: Cmd) -> bool {
    match cmd {
        Cmd::Hello { .. } => false,
        Cmd::Geometry { x, y, width, height, device_scale } => {
            st.x = x;
            st.y = y;
            st.width = width;
            st.height = height;
            st.device_scale = device_scale;
            st.host.resize(width, height, device_scale);
            apply_geometry(st);
            unsafe {
                InvalidateRect(st.hwnd, ptr::null(), 0);
            }
            render_now(st);
            false
        }
        Cmd::LoadHtml { html, url } => {
            tracing::info!(html_bytes = html.len(), %url, "UL child loading page");
            st.host.load_html_with_url(&html, &url);
            render_now(st);
            false
        }
        Cmd::SetVisible { visible } => {
            st.visible = visible;
            st.host.set_visible(visible);
            unsafe {
                if visible {
                    ShowWindow(st.hwnd, SW_SHOWNOACTIVATE);
                } else {
                    ShowWindow(st.hwnd, SW_HIDE);
                }
            }
            if visible {
                start_frame_timer(st);
                render_now(st);
                unsafe {
                    InvalidateRect(st.hwnd, ptr::null(), 0);
                }
            } else {
                stop_frame_timer(st);
            }
            false
        }
        Cmd::Focus => {
            unsafe {
                SetFocus(st.hwnd);
            }
            st.host.focus();
            false
        }
        Cmd::Unfocus => {
            st.host.unfocus();
            false
        }
        Cmd::Purge => {
            st.host.purge_memory();
            tracing::info!("UL child purge requested");
            false
        }
        Cmd::MemoryUsage => {
            let report = st.host.memory_usage();
            tracing::info!(%report, "UL child memory usage");
            false
        }
        Cmd::Shutdown => true,
    }
}

unsafe extern "system" fn child_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        unsafe {
            let cs = lparam as *const CREATESTRUCTW;
            if !cs.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, (*cs).lpCreateParams as isize);
            }
        }
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let ptr = unsafe { state_ptr(hwnd) };
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let st = unsafe { &mut *ptr };
    match msg {
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = unsafe { std::mem::zeroed() };
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            if !hdc.is_null() {
                st.host.paint(hdc);
            }
            unsafe {
                EndPaint(hwnd, &ps);
            }
            0
        }
        WM_ERASEBKGND => 1,
        WM_TIMER if wparam == TIMER_FRAME => {
            st.host.update();
            st.host.refresh_display();
            if st.host.needs_paint() || st.host.has_dirty() {
                st.host.render();
                unsafe {
                    InvalidateRect(hwnd, ptr::null(), 0);
                }
            }
            0
        }
        WM_APP_WAKE => {
            let mut destroy = false;
            while let Ok(cmd) = st.cmds.try_recv() {
                if process_cmd(st, cmd) {
                    destroy = true;
                    break;
                }
            }
            if destroy {
                unsafe {
                    DestroyWindow(hwnd);
                }
            }
            0
        }
        WM_APP_PARENT_GONE | WM_CLOSE => {
            unsafe {
                DestroyWindow(hwnd);
            }
            0
        }
        WM_DESTROY => {
            stop_frame_timer(st);
            unsafe {
                PostQuitMessage(0);
            }
            0
        }
        WM_NCDESTROY => {
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Box::from_raw(ptr));
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_LBUTTONDOWN => {
            unsafe {
                SetCapture(hwnd);
                SetFocus(hwnd);
            }
            st.host.focus();
            st.host.on_win32_message(msg, wparam, lparam);
            0
        }
        WM_LBUTTONUP => {
            st.host.on_win32_message(msg, wparam, lparam);
            unsafe {
                ReleaseCapture();
            }
            0
        }
        WM_MOUSEMOVE | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_MBUTTONDOWN | WM_MBUTTONUP
        | WM_MOUSEWHEEL | WM_MOUSEHWHEEL | WM_KEYDOWN | WM_KEYUP | WM_CHAR
        | WM_SYSKEYDOWN | WM_SYSKEYUP | WM_SYSCHAR => {
            st.host.on_win32_message(msg, wparam, lparam);
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn child_stdin_loop(
    mut stdin: io::Stdin,
    cmd_tx: Sender<Cmd>,
    pending: Arc<Mutex<HashMap<u64, Sender<Option<Vec<u8>>>>>>,
    hwnd: usize,
) {
    loop {
        match read_frame(&mut stdin) {
            Ok((FRAME_CMD, payload)) => match serde_json::from_slice::<Cmd>(&payload) {
                Ok(cmd) => {
                    if cmd_tx.send(cmd).is_err() {
                        break;
                    }
                    unsafe {
                        PostMessageW(hwnd as HWND, WM_APP_WAKE, 0, 0);
                    }
                }
                Err(e) => tracing::warn!(%e, "bad command from UI process"),
            },
            Ok((FRAME_RES_RESP, payload)) => {
                if payload.len() >= 9 {
                    let id = u64::from_le_bytes(payload[0..8].try_into().unwrap());
                    let found = payload[8] != 0;
                    let data = found.then(|| payload[9..].to_vec());
                    if let Ok(mut pending) = pending.lock() {
                        if let Some(tx) = pending.remove(&id) {
                            let _ = tx.send(data);
                        }
                    }
                }
            }
            Ok((kind, _)) => tracing::debug!(kind, "ignoring unexpected UI frame"),
            Err(e) => {
                tracing::info!(%e, "UI process pipe closed");
                break;
            }
        }
    }
    if let Ok(mut pending) = pending.lock() {
        for (_, tx) in pending.drain() {
            let _ = tx.send(None);
        }
    }
    unsafe {
        PostMessageW(hwnd as HWND, WM_APP_PARENT_GONE, 0, 0);
    }
}

fn send_event(out: &Arc<Mutex<BufWriter<io::Stdout>>>, event: &Event) -> bool {
    let Ok(payload) = serde_json::to_vec(event) else { return false; };
    if let Ok(mut out) = out.lock() {
        write_frame(&mut *out, FRAME_EVENT, &payload).is_ok()
    } else {
        false
    }
}

fn spawn_event_forwarder(
    rx: Receiver<String>,
    out: Arc<Mutex<BufWriter<io::Stdout>>>,
    make: fn(String) -> Event,
) -> JoinHandle<()> {
    thread::Builder::new()
        .name("ul-child-events".into())
        .spawn(move || {
            while let Ok(value) = rx.recv() {
                if !send_event(&out, &make(value)) {
                    break;
                }
            }
        })
        .expect("spawn child event forwarder")
}

fn run_child_window(
    hello: Cmd,
    stdin: io::Stdin,
) -> std::result::Result<(), String> {
    let Cmd::Hello {
        parent_hwnd,
        x,
        y,
        width,
        height,
        device_scale,
        sdk_dir,
        cache_dir,
        log_path,
    } = hello
    else {
        return Err("first command was not Hello".into());
    };

    let child_log = Path::new(&log_path).with_file_name("ul-child.log");
    if let Some(parent) = child_log.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let log_file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&child_log)
        .map_err(|e| format!("open child log failed: {e}"))?;
    let _ = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(tracing::Level::INFO)
        .with_writer(Mutex::new(log_file))
        .try_init();

    unsafe {
        SetProcessDpiAwarenessContext(PER_MONITOR_AWARE_V2);
    }

    let out = Arc::new(Mutex::new(BufWriter::new(io::stdout())));
    let pending: Arc<Mutex<HashMap<u64, Sender<Option<Vec<u8>>>>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let client = Arc::new(RemoteClient {
        out: Arc::clone(&out),
        pending: Arc::clone(&pending),
        next_id: AtomicU64::new(1),
    });

    let mut cfg = ul_host::UlConfig {
        sdk_dir: PathBuf::from(&sdk_dir),
        cache_dir: PathBuf::from(&cache_dir),
        log_path: PathBuf::from(&log_path),
        width,
        height,
        device_scale,
        viewport_top: 0,
        viewport_left: 0,
        ..Default::default()
    };
    cfg.max_fps = 60;
    let host = match ul_host::UlHost::new(cfg) {
        Ok(h) => h,
        Err(e) => {
            let msg = format!("Ultralight child init failed: {e}");
            tracing::error!(%msg);
            let _ = send_event(&out, &Event::Error { message: msg.clone() });
            return Err(msg);
        }
    };
    ul_host::set_resource_backing(client);
    let version = host.sdk().version();
    tracing::info!(%version, width, height, device_scale, "UL child host ready");

    let url_rx = ul_host::subscribe_urls();
    let sound_rx = ul_host::subscribe_sounds();
    let select_rx = ul_host::subscribe_selections();
    let _url_thread = spawn_event_forwarder(url_rx, Arc::clone(&out), |url| Event::Url { url });
    let _sound_thread = spawn_event_forwarder(sound_rx, Arc::clone(&out), |path| Event::Sound { path });
    let _select_thread = spawn_event_forwarder(select_rx, Arc::clone(&out), |text| Event::Selection { text });

    let (cmd_tx, cmd_rx) = unbounded::<Cmd>();
    let parent = parent_hwnd as usize as HWND;
    if parent.is_null() {
        let msg = "missing parent HWND for UL child".to_string();
        let _ = send_event(&out, &Event::Error { message: msg.clone() });
        return Err(msg);
    }

    let hwnd = unsafe {
        let instance = GetModuleHandleW(ptr::null());
        let class = wide(CHILD_CLASS);
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(child_wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: instance as HINSTANCE,
            hIcon: ptr::null_mut(),
            hCursor: LoadCursorW(ptr::null_mut(), IDC_ARROW),
            hbrBackground: ptr::null_mut(),
            lpszMenuName: ptr::null(),
            lpszClassName: class.as_ptr(),
            hIconSm: ptr::null_mut(),
        };
        RegisterClassExW(&wc);

        let state = Box::new(ChildState {
            host,
            cmds: cmd_rx,
            hwnd: ptr::null_mut(),
            x,
            y,
            width,
            height,
            device_scale,
            visible: false,
            timer_running: false,
        });
        let state_ptr = Box::into_raw(state);
        let hwnd = CreateWindowExW(
            0,
            class.as_ptr(),
            wide("EasyDictUlChild").as_ptr(),
            WS_POPUP | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
            0,
            0,
            width as i32,
            height as i32,
            ptr::null_mut(),
            ptr::null_mut(),
            instance as HINSTANCE,
            state_ptr as *const c_void,
        );
        if hwnd.is_null() {
            drop(Box::from_raw(state_ptr));
            let msg = "CreateWindowExW for UL child failed".to_string();
            let _ = send_event(&out, &Event::Error { message: msg.clone() });
            return Err(msg);
        }
        (*state_ptr).hwnd = hwnd;

        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        SetWindowLongPtrW(hwnd, GWL_STYLE, ((style & !WS_POPUP) | WS_CHILD) as isize);
        SetParent(hwnd, parent);
        apply_geometry(&mut *state_ptr);
        hwnd
    };

    let _ = send_event(&out, &Event::Ready {
        version: version.to_string(),
        pid: unsafe { GetCurrentProcessId() },
        hwnd: hwnd as usize as u64,
    });
    tracing::info!(hwnd = hwnd as usize, parent = parent as usize, x, y, width, height, "UL child window embedded");

    let hwnd_usize = hwnd as usize;
    thread::Builder::new()
        .name("ul-child-stdin".into())
        .spawn(move || child_stdin_loop(stdin, cmd_tx, pending, hwnd_usize))
        .map_err(|e| format!("spawn stdin reader: {e}"))?;

    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}

/// Entry point for the renderer child process. Call this before any normal
/// application initialization when `--ul-renderer-child` is present.
pub fn run_child() -> i32 {
    let mut stdin = io::stdin();
    let hello = match read_frame(&mut stdin) {
        Ok((FRAME_CMD, payload)) => match serde_json::from_slice::<Cmd>(&payload) {
            Ok(cmd) => cmd,
            Err(e) => return { tracing::error!(%e, "bad hello"); 2 },
        },
        _ => return 2,
    };
    match run_child_window(hello, stdin) {
        Ok(()) => 0,
        Err(_) => 1,
    }
}
