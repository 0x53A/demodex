//! Terminal view of a terminal-backed session. A vt100 emulator renders the
//! byte stream into DOM text; input comes only from the user's keys, the
//! composer and the key bar. Nothing here interprets the session's output
//! beyond drawing it (and listing visible links for explicit copy/open).
use crate::client::Client;
use demodex_protocol::{TerminalCommand, TerminalOutput};
use gloo::{events::EventListener, timers::callback::Timeout};
use std::rc::Rc;
use tokio::sync::mpsc;
use wasm_bindgen::JsCast;
use web_sys::{HtmlElement, HtmlInputElement};
use yew::prelude::*;

const ACK_EVERY: u64 = 32 * 1024;

#[derive(Properties)]
pub struct Props {
    pub client: Rc<Client>,
    pub session: String,
}
impl PartialEq for Props {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.client, &other.client) && self.session == other.session
    }
}

pub enum Msg {
    Opened(String, Result<ractor::ActorRef<TerminalOutput>, String>),
    Output(TerminalOutput),
    Render,
    Measure,
    Key(KeyboardEvent),
    Paste(String),
    Bytes(Vec<u8>),
    Composer(String),
    SendComposer(bool),
    Wheel(i32, u16, u16),
    TouchStart(f64),
    TouchMove(f64),
    Reconnect,
    Font(i32),
    Copy(String),
    Focus(bool),
    Failed(String),
}

pub struct Terminal {
    parser: vt100::Parser<Hooks>,
    view: String,
    phase: Phase,
    processed: u64,
    acked: u64,
    cols: u16,
    rows: u16,
    cell: (f64, f64),
    font: i32,
    composer: String,
    render: Option<Timeout>,
    screen_ref: NodeRef,
    probe_ref: NodeRef,
    touch: Option<f64>,
    focused: bool,
    notice: String,
    _resize: Option<EventListener>,
    sink: Option<ractor::ActorRef<TerminalOutput>>,
}

#[derive(PartialEq)]
enum Phase {
    Connecting,
    Open,
    Closed(String),
}

impl Terminal {
    fn open(&mut self, ctx: &Context<Self>) {
        self.close(ctx);
        self.view = uuid::Uuid::new_v4().to_string();
        self.phase = Phase::Connecting;
        self.processed = 0;
        self.acked = 0;
        // A fresh attach makes tmux redraw the whole screen.
        self.parser = vt100::Parser::new_with_callbacks(nz(self.rows), nz(self.cols), 0, Hooks::default());
        let (tx, mut rx) = mpsc::unbounded_channel();
        let link = ctx.link().clone();
        let client = ctx.props().client.clone();
        let (id, session, cols, rows) = (self.view.clone(), ctx.props().session.clone(), self.cols, self.rows);
        let output = link.clone();
        wasm_bindgen_futures::spawn_local(async move {
            while let Some(message) = rx.recv().await {
                output.send_message(Msg::Output(message));
            }
        });
        wasm_bindgen_futures::spawn_local(async move {
            let result = async {
                let sink = Client::terminal_sink(tx).await.map_err(|e| format!("{e:#}"))?;
                let opened = client.terminal(TerminalCommand::Open { id: id.clone(), session, cols, rows, sink: sink.clone() }).await;
                if opened.is_err() {
                    sink.stop(None);
                }
                opened.map_err(|e| format!("{e:#}")).map(|_| sink)
            }
            .await;
            link.send_message(Msg::Opened(id, result));
        });
    }
    fn close(&mut self, ctx: &Context<Self>) {
        if let Some(sink) = self.sink.take() {
            sink.stop(None);
        }
        if !self.view.is_empty() {
            let client = ctx.props().client.clone();
            let id = std::mem::take(&mut self.view);
            wasm_bindgen_futures::spawn_local(async move {
                let _ = client.terminal(TerminalCommand::Close { id }).await;
            });
        }
    }
    fn send(&self, ctx: &Context<Self>, data: Vec<u8>) {
        if self.phase != Phase::Open || data.is_empty() {
            return;
        }
        let client = ctx.props().client.clone();
        let id = self.view.clone();
        let link = ctx.link().clone();
        wasm_bindgen_futures::spawn_local(async move {
            if let Err(error) = client.terminal(TerminalCommand::Input { id, data }).await {
                link.send_message(Msg::Failed(format!("{error:#}")));
            }
        });
    }
    fn schedule_render(&mut self, ctx: &Context<Self>) {
        if self.render.is_none() {
            let link = ctx.link().clone();
            self.render = Some(Timeout::new(16, move || link.send_message(Msg::Render)));
        }
    }
    /// Fit the grid to the element using a measured monospace cell.
    fn measure(&mut self, ctx: &Context<Self>) -> bool {
        let (Some(screen), Some(probe)) = (self.screen_ref.cast::<HtmlElement>(), self.probe_ref.cast::<HtmlElement>()) else {
            return false;
        };
        let rect = probe.get_bounding_client_rect();
        if rect.width() <= 0.0 || rect.height() <= 0.0 {
            return false;
        }
        self.cell = (rect.width() / 10.0, rect.height());
        let cols = ((f64::from(screen.client_width()) - 8.0) / self.cell.0).floor().clamp(20.0, 400.0) as u16;
        let rows = ((f64::from(screen.client_height()) - 8.0) / self.cell.1).floor().clamp(5.0, 200.0) as u16;
        if (cols, rows) == (self.cols, self.rows) {
            return false;
        }
        self.cols = cols;
        self.rows = rows;
        self.parser.screen_mut().set_size(nz(rows), nz(cols));
        if self.phase == Phase::Open {
            let client = ctx.props().client.clone();
            let id = self.view.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let _ = client.terminal(TerminalCommand::Resize { id, cols, rows }).await;
            });
        }
        true
    }
    fn paste(&self, text: &str) -> Vec<u8> {
        let text = text.replace("\r\n", "\r").replace('\n', "\r");
        if self.parser.screen().bracketed_paste() {
            [b"\x1b[200~".as_slice(), text.as_bytes(), b"\x1b[201~"].concat()
        } else {
            text.into_bytes()
        }
    }
    fn wheel(&self, up: bool, col: u16, row: u16) -> Vec<u8> {
        let screen = self.parser.screen();
        if screen.mouse_protocol_mode() == vt100::MouseProtocolMode::None {
            // Without mouse reporting there is no unambiguous scroll input.
            return Vec::new();
        }
        let button = if up { 64 } else { 65 };
        match screen.mouse_protocol_encoding() {
            vt100::MouseProtocolEncoding::Sgr => format!("\x1b[<{button};{};{}M", col + 1, row + 1).into_bytes(),
            _ => vec![0x1b, b'[', b'M', 32 + button as u8, (33 + col.min(222)) as u8, (33 + row.min(222)) as u8],
        }
    }
    fn links(&self) -> Vec<String> {
        // Hyperlinks (OSC 8) carry complete URLs even when the text is cut off.
        let mut links: Vec<String> = self.parser.callbacks().links.iter().rev().cloned().collect();
        let screen = self.parser.screen();
        let (rows, cols) = screen.size();
        let mut lines = vec![String::new()];
        for row in 0..rows.get() {
            let text = screen.contents_between(row, 0, row, cols.get());
            lines.last_mut().unwrap().push_str(text.trim_end_matches(' '));
            if !screen.row_wrapped(row) {
                lines.push(String::new());
            }
        }
        for text in find_links(&lines) {
            if let demodex_protocol::LinkDestination::Web { url, .. } = demodex_protocol::links::classify(&text)
                && !links.iter().any(|l| l.starts_with(&url))
            {
                links.push(url);
            }
        }
        links
    }
}

fn url_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || "-._~:/?#[]@!$&'()*+,;=%".contains(c)
}

/// URLs in screen lines. A URL that reaches the end of its line continues on
/// following lines that consist only of URL characters, as CLIs hard-wrap
/// long links (for example sign-in URLs) themselves.
fn find_links(lines: &[String]) -> Vec<String> {
    let mut links = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index].trim();
        let mut consumed = 0;
        if let Some(start) = line.find("https://").or_else(|| line.find("http://")) {
            let tail = &line[start..];
            let end = tail.find(|c: char| !url_char(c)).unwrap_or(tail.len());
            let mut url = tail[..end].to_string();
            if end == tail.len() {
                while let Some(next) = lines.get(index + consumed + 1).map(|l| l.trim()) {
                    if next.is_empty() || !next.chars().all(url_char) || next.starts_with("http") {
                        break;
                    }
                    url.push_str(next);
                    consumed += 1;
                }
            }
            let url = url.trim_end_matches(['.', ',', ')', ']']).to_string();
            if url.len() > 10 && !links.contains(&url) {
                links.push(url);
            }
        }
        index += consumed + 1;
    }
    links
}

/// Terminal requests the view honours only through explicit user actions.
#[derive(Default)]
struct Hooks {
    /// Recent OSC 8 hyperlink targets (http/https), newest last.
    links: Vec<String>,
    /// Latest OSC 52 copy request; copied only when the user presses Copy.
    clipboard: Option<String>,
}

impl vt100::Callbacks for Hooks {
    fn unhandled_osc(&mut self, _: &mut vt100::Screen, params: &[&[u8]]) {
        if params.first() == Some(&b"8".as_slice())
            && let Some(uri) = params.get(2).and_then(|u| std::str::from_utf8(u).ok())
            && let demodex_protocol::LinkDestination::Web { url, .. } = demodex_protocol::links::classify(uri)
        {
            self.links.retain(|l| l != &url);
            self.links.push(url);
            if self.links.len() > 5 {
                self.links.remove(0);
            }
        }
    }
    fn copy_to_clipboard(&mut self, _: &mut vt100::Screen, _ty: &[u8], data: &[u8]) {
        use base64::Engine;
        if data.len() <= (1024_usize * 1024).div_ceil(3) * 4
            && let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data)
            && bytes.len() <= 1024 * 1024
        {
            self.clipboard = Some(String::from_utf8_lossy(&bytes).into_owned());
        }
    }
}

fn nz(value: u16) -> std::num::NonZeroU16 {
    std::num::NonZeroU16::new(value.max(1)).unwrap()
}

impl Component for Terminal {
    type Message = Msg;
    type Properties = Props;
    fn create(ctx: &Context<Self>) -> Self {
        let font = gloo::utils::window()
            .local_storage()
            .ok()
            .flatten()
            .and_then(|s| s.get_item("demodex.terminal.font").ok().flatten())
            .and_then(|v| v.parse().ok())
            .unwrap_or(13)
            .clamp(8, 20);
        let link = ctx.link().clone();
        let resize = EventListener::new(&gloo::utils::window(), "resize", move |_| link.send_message(Msg::Measure));
        Self {
            parser: vt100::Parser::new_with_callbacks(nz(24), nz(80), 0, Hooks::default()),
            view: String::new(),
            phase: Phase::Connecting,
            processed: 0,
            acked: 0,
            cols: 80,
            rows: 24,
            cell: (8.0, 16.0),
            font,
            composer: String::new(),
            render: None,
            screen_ref: NodeRef::default(),
            probe_ref: NodeRef::default(),
            touch: None,
            focused: false,
            notice: String::new(),
            _resize: Some(resize),
            sink: None,
        }
    }
    fn rendered(&mut self, ctx: &Context<Self>, first: bool) {
        if first {
            self.measure(ctx);
            self.open(ctx);
        }
    }
    fn changed(&mut self, ctx: &Context<Self>, _old: &Self::Properties) -> bool {
        self.open(ctx);
        true
    }
    fn destroy(&mut self, ctx: &Context<Self>) {
        self.close(ctx);
    }
    fn update(&mut self, ctx: &Context<Self>, msg: Msg) -> bool {
        match msg {
            Msg::Opened(id, result) => {
                if id != self.view {
                    // A newer view replaced this one; release the stale stream.
                    if let Ok(sink) = result {
                        sink.stop(None);
                        let client = ctx.props().client.clone();
                        wasm_bindgen_futures::spawn_local(async move {
                            let _ = client.terminal(TerminalCommand::Close { id }).await;
                        });
                    }
                    return false;
                }
                match result {
                    Ok(sink) => {
                        self.sink = Some(sink);
                        self.phase = Phase::Open;
                        // Report the measured size again in case it changed while opening.
                        let (cols, rows) = (self.cols, self.rows);
                        let client = ctx.props().client.clone();
                        wasm_bindgen_futures::spawn_local(async move {
                            let _ = client.terminal(TerminalCommand::Resize { id, cols, rows }).await;
                        });
                    }
                    Err(error) => self.phase = Phase::Closed(error),
                }
                true
            }
            Msg::Output(TerminalOutput::Data { id, data }) => {
                if id != self.view {
                    return false;
                }
                self.parser.process(&data);
                self.processed += data.len() as u64;
                if self.processed - self.acked >= ACK_EVERY {
                    self.acked = self.processed;
                    let client = ctx.props().client.clone();
                    let bytes = self.processed;
                    wasm_bindgen_futures::spawn_local(async move {
                        let _ = client.terminal(TerminalCommand::Ack { id, bytes }).await;
                    });
                }
                self.schedule_render(ctx);
                false
            }
            Msg::Output(TerminalOutput::Closed { id, reason }) => {
                if id != self.view {
                    return false;
                }
                self.phase = Phase::Closed(reason);
                true
            }
            Msg::Render => {
                self.render = None;
                true
            }
            Msg::Measure => self.measure(ctx),
            Msg::Key(event) => {
                // Leave copy shortcuts to the browser while text is selected.
                let selected = gloo::utils::window().get_selection().ok().flatten().is_some_and(|s| !s.is_collapsed());
                if selected && (event.ctrl_key() || event.meta_key()) && event.key().eq_ignore_ascii_case("c") {
                    return false;
                }
                if let Some(bytes) = key_bytes(&event, self.parser.screen().application_cursor()) {
                    event.prevent_default();
                    self.send(ctx, bytes);
                }
                false
            }
            Msg::Paste(text) => {
                let bytes = self.paste(&text);
                self.send(ctx, bytes);
                false
            }
            Msg::Bytes(bytes) => {
                self.send(ctx, bytes);
                if let Some(screen) = self.screen_ref.cast::<HtmlElement>()
                    && self.focused
                {
                    let _ = screen.focus();
                }
                false
            }
            Msg::Composer(text) => {
                self.composer = text;
                false
            }
            Msg::SendComposer(enter) => {
                let text = std::mem::take(&mut self.composer);
                let mut bytes = self.paste(&text);
                if enter {
                    bytes.push(b'\r');
                }
                self.send(ctx, bytes);
                true
            }
            Msg::Wheel(lines, col, row) => {
                let mut bytes = Vec::new();
                for _ in 0..lines.unsigned_abs().min(20) {
                    bytes.extend(self.wheel(lines < 0, col, row));
                }
                self.send(ctx, bytes);
                false
            }
            Msg::TouchStart(y) => {
                self.touch = Some(y);
                false
            }
            Msg::TouchMove(y) => {
                let Some(start) = self.touch else { return false };
                let lines = ((start - y) / self.cell.1).trunc() as i32;
                if lines != 0 {
                    self.touch = Some(start - f64::from(lines) * self.cell.1);
                    // Swiping up shows older content, like scrolling the wheel up.
                    ctx.link().send_message(Msg::Wheel(-lines, 0, 0));
                }
                false
            }
            Msg::Reconnect => {
                self.open(ctx);
                true
            }
            Msg::Font(delta) => {
                self.font = (self.font + delta).clamp(8, 20);
                if let Some(storage) = gloo::utils::window().local_storage().ok().flatten() {
                    let _ = storage.set_item("demodex.terminal.font", &self.font.to_string());
                }
                let link = ctx.link().clone();
                Timeout::new(0, move || link.send_message(Msg::Measure)).forget();
                true
            }
            Msg::Copy(text) => {
                let clipboard = gloo::utils::window().navigator().clipboard();
                let link = ctx.link().clone();
                wasm_bindgen_futures::spawn_local(async move {
                    let copied = wasm_bindgen_futures::JsFuture::from(clipboard.write_text(&text)).await.is_ok();
                    link.send_message(Msg::Failed(if copied { "Copied.".into() } else { "Copy failed; select the text instead.".into() }));
                });
                false
            }
            Msg::Focus(focused) => {
                self.focused = focused;
                true
            }
            Msg::Failed(notice) => {
                self.notice = notice;
                true
            }
        }
    }
    fn view(&self, ctx: &Context<Self>) -> Html {
        let link = ctx.link();
        let screen = self.parser.screen();
        let (rows, cols) = screen.size();
        let (cursor_row, cursor_col) = screen.cursor_position();
        let show_cursor = !screen.hide_cursor() && self.phase == Phase::Open;
        let mut lines = Vec::with_capacity(usize::from(rows.get()));
        for row in 0..rows.get() {
            let mut spans: Vec<Html> = Vec::new();
            let mut run = String::new();
            let mut style = Style::default();
            for col in 0..cols.get() {
                let Some(cell) = screen.cell(row, col) else { continue };
                if cell.is_wide_continuation() {
                    continue;
                }
                let cursor = show_cursor && row == cursor_row && col == cursor_col;
                let next = Style::of(cell, cursor);
                if next != style && !run.is_empty() {
                    spans.push(style.span(std::mem::take(&mut run)));
                }
                style = next;
                run.push_str(if cell.has_contents() { cell.contents() } else { " " });
            }
            if !run.is_empty() {
                spans.push(style.span(run));
            }
            lines.push(html! {<div class="terminal-row">{for spans}</div>});
        }
        let cell_height = self.cell.1;
        let cell_width = self.cell.0;
        let onwheel = link.batch_callback(move |event: WheelEvent| {
            event.prevent_default();
            let lines = (event.delta_y() / cell_height.max(1.0)).round() as i32;
            let lines = if lines == 0 { event.delta_y().signum() as i32 } else { lines };
            let target: HtmlElement = event.current_target()?.dyn_into().ok()?;
            let rect = target.get_bounding_client_rect();
            let col = ((f64::from(event.client_x()) - rect.left()) / cell_width).max(0.0) as u16;
            let row = ((f64::from(event.client_y()) - rect.top()) / cell_height).max(0.0) as u16;
            (lines != 0).then_some(Msg::Wheel(lines, col, row))
        });
        let ontouchstart = link.batch_callback(|event: TouchEvent| event.touches().get(0).map(|t| Msg::TouchStart(f64::from(t.client_y()))));
        let ontouchmove = link.batch_callback(|event: TouchEvent| {
            if event.touches().length() != 1 {
                return None;
            }
            event.prevent_default();
            event.touches().get(0).map(|t| Msg::TouchMove(f64::from(t.client_y())))
        });
        let onpaste = link.batch_callback(|event: Event| {
            let event: web_sys::ClipboardEvent = event.dyn_into().ok()?;
            event.prevent_default();
            event.clipboard_data()?.get_data("text/plain").ok().map(Msg::Paste)
        });
        let keys: [(&str, &str, &'static [u8]); 10] = [
            ("Esc", "Escape", b"\x1b"),
            ("Tab", "Tab", b"\t"),
            ("⇧Tab", "Shift+Tab", b"\x1b[Z"),
            ("↑", "Up", b"\x1b[A"),
            ("↓", "Down", b"\x1b[B"),
            ("←", "Left", b"\x1b[D"),
            ("→", "Right", b"\x1b[C"),
            ("⏎", "Enter", b"\r"),
            ("^C", "Control+C", b"\x03"),
            ("^D", "Control+D", b"\x04"),
        ];
        let application = screen.application_cursor();
        let links = self.links();
        let open = self.phase == Phase::Open;
        let contents = screen.contents();
        html! {<section class="terminal" aria-label="Terminal">
            <div class={classes!("terminal-screen", self.focused.then_some("focused"))} ref={self.screen_ref.clone()} tabindex="0"
                style={format!("font-size:{}px", self.font)}
                role="textbox" aria-multiline="true" aria-label="Terminal screen; type to send keys"
                onkeydown={link.callback(Msg::Key)} {onpaste} {onwheel} {ontouchstart} {ontouchmove}
                onfocus={link.callback(|_| Msg::Focus(true))} onblur={link.callback(|_| Msg::Focus(false))}>
                <span class="terminal-probe" ref={self.probe_ref.clone()} aria-hidden="true">{"MMMMMMMMMM"}</span>
                {for lines}
                {match &self.phase {
                    Phase::Connecting => html! {<div class="terminal-overlay" role="status">{"Attaching…"}</div>},
                    Phase::Open => Html::default(),
                    Phase::Closed(reason) => html! {<div class="terminal-overlay" role="status"><span>{reason.clone()}</span>
                        <button onclick={link.callback(|_| Msg::Reconnect)}>{"Attach again"}</button></div>},
                }}
            </div>
            <div class="terminal-keys" role="group" aria-label="Terminal keys">
                {for keys.iter().map(|(label, name, bytes)| {
                    let bytes = match (*name, application) {
                        ("Up", true) => b"\x1bOA".to_vec(),
                        ("Down", true) => b"\x1bOB".to_vec(),
                        ("Left", true) => b"\x1bOD".to_vec(),
                        ("Right", true) => b"\x1bOC".to_vec(),
                        _ => bytes.to_vec(),
                    };
                    html! {<button type="button" disabled={!open} aria-label={*name} title={*name}
                        onmousedown={Callback::from(|e: MouseEvent| e.prevent_default())}
                        onclick={link.callback(move |_| Msg::Bytes(bytes.clone()))}>{*label}</button>}
                })}
                <span class="terminal-font">
                    <button type="button" aria-label="Smaller text" onclick={link.callback(|_| Msg::Font(-1))}>{"A−"}</button>
                    <button type="button" aria-label="Larger text" onclick={link.callback(|_| Msg::Font(1))}>{"A+"}</button>
                </span>
            </div>
            <form class="terminal-composer" onsubmit={link.callback(|e: SubmitEvent| { e.prevent_default(); Msg::SendComposer(true) })}>
                <input type="text" value={self.composer.clone()} disabled={!open} autocomplete="off" autocapitalize="off" spellcheck="false"
                    placeholder="Type text, then Send (adds Enter) or Insert"
                    aria-label="Text to send to the terminal"
                    oninput={link.callback(|e: InputEvent| Msg::Composer(e.target_unchecked_into::<HtmlInputElement>().value()))}/>
                <button type="button" disabled={!open} onclick={link.callback(|_| Msg::SendComposer(false))}>{"Insert"}</button>
                <button type="submit" class="primary" disabled={!open}>{"Send"}</button>
            </form>
            {if links.is_empty() { Html::default() } else { html! {<details class="terminal-links"><summary>{format!("Links on screen ({})", links.len())}</summary>
                {for links.into_iter().map(|url| {
                    let copy = url.clone();
                    let target = url.clone();
                    html! {<div class="terminal-link"><code>{url.clone()}</code>
                        <button type="button" onclick={link.callback(move |_| Msg::Copy(copy.clone()))}>{"Copy"}</button>
                        <button type="button" onclick={Callback::from(move |_| { let _ = gloo::utils::window().open_with_url_and_target_and_features(&target, "_blank", "noopener,noreferrer"); })}>{"Open"}</button>
                    </div>}
                })}
            </details>} }}
            {match &self.parser.callbacks().clipboard { Some(text) => { let copy = text.clone(); html! {<div class="terminal-link" role="status"><span>{format!("The terminal offered {} characters to copy.", text.chars().count())}</span>
                <button type="button" onclick={link.callback(move |_| Msg::Copy(copy.clone()))}>{"Copy"}</button></div>} } None => Html::default() }}
            <div class="terminal-footer">
                <button type="button" onclick={link.callback(move |_| Msg::Copy(contents.clone()))}>{"Copy screen text"}</button>
                <small class="muted">{format!("{}×{} · ", self.cols, self.rows)}{match &self.phase { Phase::Open => "attached", Phase::Connecting => "attaching", Phase::Closed(_) => "detached" }}</small>
                {if self.notice.is_empty() { Html::default() } else { html! {<small role="status">{self.notice.clone()}</small>} }}
            </div>
        </section>}
    }
}

#[derive(Clone, Default, PartialEq)]
struct Style {
    fg: vt100::Color,
    bg: vt100::Color,
    bold: bool,
    dim: bool,
    italic: bool,
    underline: bool,
    inverse: bool,
}

impl Style {
    fn of(cell: &vt100::Cell, cursor: bool) -> Self {
        Self {
            fg: cell.fgcolor(),
            bg: cell.bgcolor(),
            bold: cell.bold(),
            dim: cell.dim(),
            italic: cell.italic(),
            underline: cell.underline(),
            inverse: cell.inverse() != cursor,
        }
    }
    fn span(&self, text: String) -> Html {
        let (mut fg, mut bg) = (color(self.fg, true), color(self.bg, false));
        if self.inverse {
            std::mem::swap(&mut fg, &mut bg);
            fg = fg.or(Some("var(--terminal-bg)".into()));
            bg = bg.or(Some("var(--terminal-fg)".into()));
        }
        let mut style = String::new();
        if let Some(fg) = fg {
            style += &format!("color:{fg};");
        }
        if let Some(bg) = bg {
            style += &format!("background:{bg};");
        }
        let class = classes!(self.bold.then_some("b"), self.dim.then_some("d"), self.italic.then_some("i"), self.underline.then_some("u"));
        if style.is_empty() && class.is_empty() {
            return html! {<span>{text}</span>};
        }
        html! {<span class={class} style={style}>{text}</span>}
    }
}

const PALETTE: [&str; 16] = [
    "#1b1b1b", "#d9534f", "#7bb662", "#d8a94a", "#5b8fd6", "#b77bc9", "#4fb3b3", "#d6d0c4",
    "#6b6b6b", "#ff7a6b", "#9fdc80", "#ffcf6b", "#86b2f5", "#d8a3ea", "#7fd8d8", "#f3eee4",
];

fn color(color: vt100::Color, _foreground: bool) -> Option<String> {
    match color {
        vt100::Color::Default => None,
        vt100::Color::Idx(index) if index < 16 => Some(PALETTE[usize::from(index)].into()),
        vt100::Color::Idx(index) if index < 232 => {
            let index = index - 16;
            let level = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
            Some(format!("#{:02x}{:02x}{:02x}", level(index / 36), level((index / 6) % 6), level(index % 6)))
        }
        vt100::Color::Idx(index) => {
            let gray = 8 + (index - 232) * 10;
            Some(format!("#{gray:02x}{gray:02x}{gray:02x}"))
        }
        vt100::Color::Rgb(r, g, b) => Some(format!("#{r:02x}{g:02x}{b:02x}")),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn wrapped_links_are_joined() {
        let lines: Vec<String> = ["Open the URL below:", "─────", "https://example.com/auth?a=1&b", "=2%3A&state=x", "─────", "see http://x.org/y. and more"]
            .iter().map(|s| s.to_string()).collect();
        assert_eq!(super::find_links(&lines), vec!["https://example.com/auth?a=1&b=2%3A&state=x".to_string(), "http://x.org/y".to_string()]);
    }
}

/// Translate a key press into the bytes an xterm would send.
fn key_bytes(event: &KeyboardEvent, application_cursor: bool) -> Option<Vec<u8>> {
    if event.meta_key() || event.is_composing() {
        return None;
    }
    let key = event.key();
    let (ctrl, alt, shift) = (event.ctrl_key(), event.alt_key(), event.shift_key());
    let modifier = 1 + u8::from(shift) + 2 * u8::from(alt) + 4 * u8::from(ctrl);
    let cursor = |letter: char| -> Vec<u8> {
        if modifier > 1 {
            format!("\x1b[1;{modifier}{letter}").into_bytes()
        } else if application_cursor {
            format!("\x1bO{letter}").into_bytes()
        } else {
            format!("\x1b[{letter}").into_bytes()
        }
    };
    let tilde = |code: u8| -> Vec<u8> {
        if modifier > 1 { format!("\x1b[{code};{modifier}~").into_bytes() } else { format!("\x1b[{code}~").into_bytes() }
    };
    let bytes = match key.as_str() {
        "Enter" => if alt { b"\x1b\r".to_vec() } else { b"\r".to_vec() },
        "Backspace" => if ctrl { vec![0x08] } else if alt { b"\x1b\x7f".to_vec() } else { vec![0x7f] },
        "Tab" => if shift { b"\x1b[Z".to_vec() } else { b"\t".to_vec() },
        "Escape" => vec![0x1b],
        "ArrowUp" => cursor('A'),
        "ArrowDown" => cursor('B'),
        "ArrowRight" => cursor('C'),
        "ArrowLeft" => cursor('D'),
        "Home" => cursor('H'),
        "End" => cursor('F'),
        "Insert" => tilde(2),
        "Delete" => tilde(3),
        "PageUp" => tilde(5),
        "PageDown" => tilde(6),
        "F1" => b"\x1bOP".to_vec(),
        "F2" => b"\x1bOQ".to_vec(),
        "F3" => b"\x1bOR".to_vec(),
        "F4" => b"\x1bOS".to_vec(),
        "F5" => tilde(15),
        "F6" => tilde(17),
        "F7" => tilde(18),
        "F8" => tilde(19),
        "F9" => tilde(20),
        "F10" => tilde(21),
        "F11" => tilde(23),
        "F12" => tilde(24),
        _ => {
            let mut chars = key.chars();
            let (Some(c), None) = (chars.next(), chars.next()) else { return None };
            // Ctrl+Shift combinations stay with the browser (copy/paste).
            if ctrl && shift {
                return None;
            }
            let mut bytes = if ctrl {
                match c.to_ascii_lowercase() {
                    c @ 'a'..='z' => vec![c as u8 - b'a' + 1],
                    ' ' | '@' | '2' => vec![0],
                    '[' | '3' => vec![0x1b],
                    '\\' | '4' => vec![0x1c],
                    ']' | '5' => vec![0x1d],
                    '^' | '6' => vec![0x1e],
                    '_' | '-' | '7' => vec![0x1f],
                    _ => return None,
                }
            } else {
                c.to_string().into_bytes()
            };
            if alt {
                bytes.insert(0, 0x1b);
            }
            bytes
        }
    };
    Some(bytes)
}
