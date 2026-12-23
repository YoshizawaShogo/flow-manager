//! TUI が開いた GUI とのやり取り。
//!
//! ブランチに移ると、最初の TUI の中で別の TUI が動く。GUI はブランチごとに開き直さず、最初の TUI が 1 つだけ
//! 持ち、今動いている TUI との間を中継する。中継は、本人だけがつなげる接続口で行う(`session` と同じ)。

use std::io::BufReader;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use fm_engine::link::{self, Message};
use fm_engine::{Workspace, session};

use super::AppEvent;

/// GUI の持ち主。
#[derive(Clone)]
pub enum Gui {
    /// 自分で開いて持つ(最初に起動した TUI)。
    Own(Host),
    /// 自分を開いた TUI が持っている(ブランチの TUI)。
    Through(Sender<Message>),
}

impl Gui {
    /// 開く。結果は `AppEvent::GuiOpened` などで届く。`show` は、最初に見せるブランチ。
    pub fn open(&self, show: &str) {
        match self {
            Gui::Own(h) => h.open(show.to_string()),
            Gui::Through(to) => {
                let _ = to.send(Message::OpenGui { show: show.into() });
            }
        }
    }
}

#[derive(Clone)]
pub struct Host {
    ws: Workspace,
    tx: Sender<AppEvent>,
    ends: Arc<Mutex<Ends>>,
}

/// 中継する両端。
#[derive(Default)]
struct Ends {
    gui: Option<Sender<Message>>,
    opening: bool,
    /// 今動いている、ブランチの TUI。いなければ、自分が受ける。
    inner: Option<Sender<Message>>,
}

impl Host {
    pub fn new(ws: &Workspace, tx: Sender<AppEvent>) -> Self {
        Self {
            ws: ws.clone(),
            tx,
            ends: Arc::default(),
        }
    }

    fn ends(&self) -> MutexGuard<'_, Ends> {
        self.ends.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn open(&self, show: String) {
        {
            let mut e = self.ends();
            if let Some(gui) = &e.gui {
                let _ = gui.send(Message::Raise);
                return;
            }
            if std::mem::replace(&mut e.opening, true) {
                return;
            }
        }
        let me = self.clone();
        std::thread::spawn(move || {
            let result = crate::commands::gui::open(&me.ws, Some(&show));
            me.ends().opening = false;
            match result {
                Ok(mut child) => {
                    if let (Some(to), Some(from)) = (child.stdin.take(), child.stdout.take()) {
                        me.opened(link::sender(to));
                        link::receive(BufReader::new(from), |m| me.heard(m));
                    }
                    let _ = child.wait();
                }
                Err(e) => me.tell(
                    Message::Problem(format!("{e:#}")),
                    AppEvent::Problem(format!("{e:#}")),
                ),
            }
            me.ends().gui = None;
            me.tell(Message::GuiClosed, AppEvent::GuiClosed);
        });
    }

    fn opened(&self, gui: Sender<Message>) {
        let mut e = self.ends();
        e.gui = Some(gui.clone());
        if let Some(inner) = &e.inner {
            let _ = inner.send(Message::GuiOpened);
        }
        drop(e);
        let _ = self.tx.send(AppEvent::GuiOpened(gui));
    }

    /// 開閉は自分にも伝える(戻ってきたときに分かるように)。
    fn tell(&self, inner: Message, own: AppEvent) {
        if let Some(i) = &self.ends().inner {
            let _ = i.send(inner);
            // 中の TUI が知らせたものを、戻ってからもう一度出さない。
            if matches!(own, AppEvent::Problem(_)) {
                return;
            }
        }
        let _ = self.tx.send(own);
    }

    /// GUI から届いたものを、今動いている TUI に渡す。
    fn heard(&self, m: Message) -> bool {
        if let Some(i) = &self.ends().inner
            && i.send(m.clone()).is_ok()
        {
            return true;
        }
        self.tx.send(AppEvent::Gui(m)).is_ok()
    }

    /// ブランチの TUI がつなぐ接続口を用意する。手放すと閉じる。
    pub fn relay(&self) -> Option<Relay> {
        let name = format!(
            "fm-gui-{}-{}.sock",
            std::process::id(),
            fm_engine::hash::now_ms()
        );
        let path = fm_engine::who::private_dir()?.join(name);
        let listener = session::listen(&path).ok()?;
        listener.set_nonblocking(true).ok()?;
        let done = Arc::new(AtomicBool::new(false));
        let (me, stop) = (self.clone(), Arc::clone(&done));
        std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((s, _)) if session::is_me(&s) => {
                        me.serve(&s);
                        return;
                    }
                    _ => std::thread::sleep(Duration::from_millis(20)),
                }
            }
        });
        Some(Relay { path, done })
    }

    /// つながったブランチの TUI と、GUI の間を中継する。切れたら戻る。
    fn serve(&self, s: &UnixStream) {
        let _ = s.set_nonblocking(false);
        let (Ok(r), Ok(w)) = (s.try_clone(), s.try_clone()) else {
            return;
        };
        let inner = link::sender(w);
        {
            let mut e = self.ends();
            if e.gui.is_some() {
                let _ = inner.send(Message::GuiOpened);
            }
            e.inner = Some(inner);
        }
        link::receive(BufReader::new(r), |m| {
            match m {
                Message::OpenGui { show } => self.open(show),
                m => {
                    if let Some(gui) = &self.ends().gui {
                        let _ = gui.send(m);
                    }
                }
            }
            true
        });
        self.ends().inner = None;
    }
}

pub struct Relay {
    pub path: PathBuf,
    done: Arc<AtomicBool>,
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.done.store(true, Ordering::SeqCst);
        let _ = std::fs::remove_file(&self.path);
    }
}

/// 自分を開いた TUI の中継につなぐ。
pub fn through(path: &Path, tx: Sender<AppEvent>) -> Option<Gui> {
    let s = UnixStream::connect(path).ok().filter(session::is_me)?;
    let to = link::sender(s.try_clone().ok()?);
    let gui = to.clone();
    std::thread::spawn(move || {
        link::receive(BufReader::new(s), |m| {
            let e = match m {
                Message::GuiOpened => AppEvent::GuiOpened(gui.clone()),
                Message::GuiClosed => AppEvent::GuiClosed,
                Message::Problem(p) => AppEvent::Problem(p),
                m => AppEvent::Gui(m),
            };
            tx.send(e).is_ok()
        });
    });
    Some(Gui::Through(to))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{Receiver, channel};

    fn next<T>(rx: &Receiver<T>) -> T {
        rx.recv_timeout(Duration::from_secs(5)).expect("a message")
    }

    #[test]
    fn a_gui_talks_to_whichever_tui_is_in_front() {
        let ws = Workspace {
            root: "/proj/x".into(),
            variant: None,
        };
        let (tx, outer) = channel();
        let host = Host::new(&ws, tx);
        let (gui, at_gui) = channel();
        host.opened(gui);
        assert!(matches!(next(&outer), AppEvent::GuiOpened(_)));
        let open = |b: &str| Message::Open { branch: b.into() };
        assert!(host.heard(open("a")));
        assert!(matches!(next(&outer), AppEvent::Gui(m) if m == open("a")));

        // ブランチの TUI がつながったら、そちらと話す。
        let relay = host.relay().unwrap();
        let (tx, inner) = channel();
        let Some(Gui::Through(to)) = through(&relay.path, tx) else {
            panic!("not connected");
        };
        assert!(matches!(next(&inner), AppEvent::GuiOpened(_)));
        let show = Message::Show { branch: "b".into() };
        to.send(show.clone()).unwrap();
        assert_eq!(next(&at_gui), show);
        assert!(host.heard(open("c")));
        assert!(matches!(next(&inner), AppEvent::Gui(m) if m == open("c")));
        assert!(outer.try_recv().is_err());
        drop(relay);
    }
}
