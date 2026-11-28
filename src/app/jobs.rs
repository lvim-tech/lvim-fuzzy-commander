//! Jobs: starting a file operation or a command, the list of the running ones, and what their reports do.

use super::*;

impl App {
    pub(super) fn start_job(&mut self, kind: JobKind, sources: Vec<PathBuf>, dest: Option<PathBuf>) {
        self.start_job_masked(kind, sources, dest, None)
    }

    pub(super) fn start_job_masked(&mut self, kind: JobKind, sources: Vec<PathBuf>, dest: Option<PathBuf>, mask: Option<String>) {
        if sources.is_empty() {
            return;
        }
        let job = wake_on(ops::start(kind, sources, dest, mask), self.wake_tx.clone());
        self.add_job(job);
    }

    pub(super) fn add_job(&mut self, job: Job) -> u32 {
        let id = self.next_job;
        self.next_job += 1;
        self.jobs.push(RunningJob { id, job, done: 0, total: 0, file: String::new(), started: Instant::now() });
        id
    }

    /// Read what every running operation reports: progress, a conflict to ask about, the end.
    pub(super) fn pump_job(&mut self) {
        let mut i = 0;
        while i < self.jobs.len() {
            let mut finished = None;
            loop {
                let rj = &mut self.jobs[i];
                match rj.job.rx.try_recv() {
                    Ok(Report::Progress { done, total, file }) => {
                        rj.done = done;
                        rj.total = total;
                        rj.file = file;
                    }
                    Ok(Report::Ask { target, answer }) => self.asks.push_back((target, answer)),
                    Ok(Report::Done { count, errors, undo }) => {
                        finished = Some((count, errors, undo));
                        break;
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        finished = Some((0, Vec::new(), Vec::new()));
                        break;
                    }
                }
            }
            let Some((count, errors, undo)) = finished else {
                i += 1;
                continue;
            };
            let rj = self.jobs.remove(i);
            let kind = rj.job.kind;
            if self.arc_enter.as_ref().is_some_and(|a| a.job == rj.id) {
                let a = self.arc_enter.take().expect("checked above");
                if errors.is_empty() {
                    // the archive is unpacked: enter it (not an operation to undo)
                    let _ = std::fs::write(a.root.with_file_name("done"), "");
                    if self.tab == a.tab && a.panel < 2 {
                        self.panels[a.panel].enter_archive(a.archive, a.root);
                        self.pv_follow();
                    }
                    continue;
                }
            }
            if let Some(f) = self.fetch_jobs.remove(&rj.id) {
                self.fetching.remove(&f.cache);
                if errors.is_empty() && f.cache.exists() {
                    self.after_fetch.push((f.cache, f.then));
                } else {
                    let why = errors.first().cloned().unwrap_or_else(|| "the server did not let the file be downloaded".into());
                    self.fetch_failed.insert(f.key.clone(), why.clone());
                    // a preview that cannot be had is said in its place, not in a dialog on every file the cursor passes
                    if matches!(f.then, AfterFetch::Preview) {
                        self.toast(format!("no preview: {why}"), true);
                    } else {
                        self.dialog = Some(Dialog::Message { title: "Download failed".into(), lines: errors });
                    }
                }
                continue;
            }
            if !undo.is_empty() {
                self.redo.clear();
                self.undo.push(undo);
            }
            for p in &mut self.panels {
                p.marked.clear();
                p.reload();
            }
            if errors.is_empty() {
                self.toast(format!("{}: {count} done", kind.label()), false);
            } else {
                self.dialog = Some(Dialog::Message {
                    title: format!("{}: {count} done, {} failed", kind.label(), errors.len()),
                    lines: errors,
                });
            }
        }
        // one conflict at a time, when no other dialog is open
        if self.dialog.is_none()
            && let Some((target, answer)) = self.asks.pop_front()
        {
            self.dialog = Some(Dialog::Conflict { target, answer });
        }
    }

    // ── keys ────────────────────────────────────────────────────────────────────────────────────────
}
