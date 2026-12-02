use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

#[derive(Default)]
pub struct Progress {
    pub bytes: AtomicU64,
    pub total: AtomicU64,
    pub files: AtomicU64,
    pub cancel: AtomicBool,
    pub current: Mutex<String>,
}

impl Progress {
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Relaxed)
    }
    pub fn set_current(&self, s: impl Into<String>) {
        *self.current.lock().unwrap() = s.into();
    }
    pub fn add(&self, n: u64) {
        self.bytes.fetch_add(n, Relaxed);
    }
}

pub struct Job {
    pub id: usize,
    pub title: String,
    pub p: Arc<Progress>,
    handle: Option<JoinHandle<()>>,
}

pub struct Jobs {
    pub list: Vec<Job>,
    tx: Sender<(usize, Vec<String>)>,
    rx: Receiver<(usize, Vec<String>)>,
    next: usize,
}

impl Jobs {
    pub fn new() -> Self {
        let (tx, rx) = channel();
        Jobs { list: Vec::new(), tx, rx, next: 0 }
    }

    /// Run `f` on a thread. It returns error messages (empty = success).
    pub fn spawn(&mut self, title: String, f: impl FnOnce(&Progress) -> Vec<String> + Send + 'static) {
        let p = Arc::new(Progress::default());
        let (id, tx, p2) = (self.next, self.tx.clone(), p.clone());
        self.next += 1;
        let handle = std::thread::spawn(move || {
            let errs = f(&p2);
            let _ = tx.send((id, errs));
        });
        self.list.push(Job { id, title, p, handle: Some(handle) });
    }

    /// Finished jobs since last call: (title, errors).
    pub fn poll(&mut self) -> Vec<(String, Vec<String>)> {
        let mut out = Vec::new();
        while let Ok((id, errs)) = self.rx.try_recv() {
            if let Some(i) = self.list.iter().position(|j| j.id == id) {
                let mut j = self.list.remove(i);
                if let Some(h) = j.handle.take() {
                    let _ = h.join();
                }
                out.push((j.title, errs));
            }
        }
        out
    }

    /// Cancel everything and wait, so no half-written files are left behind.
    pub fn cancel_all_and_wait(&mut self) {
        for j in &self.list {
            j.p.cancel.store(true, Relaxed);
        }
        for j in &mut self.list {
            if let Some(h) = j.handle.take() {
                let _ = h.join();
            }
        }
    }
}
