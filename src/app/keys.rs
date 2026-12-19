//! The keys: what a key does in each place (`key_inner`).

use super::*;

impl App {
    pub(super) fn key_inner(&mut self, mut k: KeyEvent, term: &mut Term) -> std::io::Result<()> {
        // Ctrl-c q quits (Ctrl-q is left to the host: in Neovim it sends the choice to the quickfix list). Any other
        // key after Ctrl-c is just that key.
        if self.dialog.is_none() {
            let ctrl_only = k.modifiers.contains(KeyModifiers::CONTROL);
            if std::mem::take(&mut self.ctrl_c) {
                if k.code == KeyCode::Char('q') && !ctrl_only {
                    self.quit = true;
                    return Ok(());
                }
            } else if k.code == KeyCode::Char('c') && ctrl_only {
                self.ctrl_c = true;
                return Ok(());
            }
        }
        if self.viewer && self.dialog.is_none() && self.footer_focus.is_none() && self.tab_focus.is_none() {
            return self.viewer_key(k);
        }
        // the quick view's directory listing is read again after any key (an operation may change it)
        // Shift + a letter as some terminals and multiplexers send it (zellij, the kitty protocol): the
        // letter in lower case with SHIFT. As the upper-case letter, so `H`, `S`, `O`, `G`, `J` work everywhere.
        if let KeyCode::Char(c) = k.code
            && k.modifiers.contains(KeyModifiers::SHIFT)
            && c.is_ascii_lowercase()
        {
            k.code = KeyCode::Char(c.to_ascii_uppercase());
        }
        if self.dialog.is_some() {
            self.dialog_key(k, term)?;
            return Ok(());
        }
        if self.tab_focus.is_some() && !self.help {
            return self.tab_key(k);
        }
        if self.footer_focus.is_some() && !self.help {
            return self.footer_key(k, term);
        }
        // Ctrl-j: down onto the button bar; Ctrl-k from the panels: up, out of lvc (Zellij)
        if k.code == KeyCode::Char('j') && k.modifiers.contains(KeyModifiers::CONTROL) && !self.help {
            self.footer_focus = Some(0);
            self.chord = false;
            return Ok(());
        }
        if k.code == KeyCode::Char('k') && k.modifiers.contains(KeyModifiers::CONTROL) && !self.help {
            self.chord = false;
            // with several tabs the first Ctrl-k goes up onto the tab bar, the next one out of lvc
            if self.tabs.len() > 1 {
                self.tab_focus = Some(self.tab);
                return Ok(());
            }
            leave("up");
            return Ok(());
        }
        if self.help {
            // the help is a list: j / k (arrows, PgUp / PgDn, g / G) move, Esc / q / F1 / Enter close
            let n = self.help_items().len();
            let page = self.term_rows.saturating_sub(6).max(1);
            match k.code {
                KeyCode::Char('j') | KeyCode::Down => self.help_sel = (self.help_sel + 1).min(n.saturating_sub(1)),
                KeyCode::Char('k') | KeyCode::Up => self.help_sel = self.help_sel.saturating_sub(1),
                KeyCode::PageDown | KeyCode::Char('d') => self.help_sel = (self.help_sel + page).min(n.saturating_sub(1)),
                KeyCode::PageUp | KeyCode::Char('u') => self.help_sel = self.help_sel.saturating_sub(page),
                KeyCode::Char('g') | KeyCode::Home => self.help_sel = 0,
                KeyCode::Char('G') | KeyCode::End => self.help_sel = n.saturating_sub(1),
                KeyCode::Esc | KeyCode::Char('q') | KeyCode::F(1) | KeyCode::Enter => self.help = false,
                _ => {}
            }
            return Ok(());
        }
        // the player's keys while it is open (`v p`): Esc / q close it (the sound stops, the preview is the file's
        // again); a key that is not one of the player's does nothing
        if self.player_mode && !self.help && !self.searching && !self.chord && self.group.is_none() {
            if matches!(k.code, KeyCode::Esc | KeyCode::Char('q')) && k.modifiers.is_empty() {
                self.player.stop();
                self.player_mode = false;
                return Ok(());
            }
            if let Some(a) = lvim_player::view::act_for(&k) {
                self.player.act(a);
                if self.player.path().is_none() {
                    self.player_mode = false;
                }
            }
            // as in a key group: a key that is not one of the player's does nothing (Esc / q leave)
            return Ok(());
        }
        let page = self.list_rects[self.active].h.max(1) as isize;
        // an operation runs: Esc cancels it
        if let Some(rj) = self.jobs.last()
            && k.code == KeyCode::Esc
            && self.dialog.is_none()
        {
            rj.job.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            return Ok(());
        }
        // an open key group has the keys: Ctrl / Alt keys of the panels do nothing under it
        if !self.searching && !self.chord && self.group.is_some() && k.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) {
            return Ok(());
        }
        // a key group: its first letter, then the command's
        if !self.searching && !self.chord && !k.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) {
            if let Some(g) = self.group.take() {
                if !matches!(k.code, KeyCode::Left | KeyCode::Right) {
                    self.footer_off = 0;
                }
                let sub = self.sub.take();
                match k.code {
                    // Esc in a sub-group goes up to the group, in the group it closes it
                    KeyCode::Esc => {
                        if sub.is_some() {
                            self.group = Some(g);
                        }
                    }
                    KeyCode::Left | KeyCode::Right => {
                        self.group = Some(g);
                        self.sub = sub;
                        self.footer_scroll(if k.code == KeyCode::Left { -1 } else { 1 });
                    }
                    KeyCode::Char(c) => match self.group_command(g, sub, c) {
                        GroupHit::Top => {
                            self.pm().cursor = 0;
                            self.pv_follow();
                        }
                        GroupHit::Tab(n) => {
                            if n < self.tabs.len() {
                                self.go_tab(n);
                            }
                        }
                        GroupHit::Command(code) => {
                            // as the command's own key, so `[keys]` that moved it does not stop it
                            k = KeyEvent::new(code, KeyModifiers::NONE);
                            self.chord = true;
                            self.synthetic = true;
                            return self.key(k, term);
                        }
                        GroupHit::Fkey(ev) => {
                            self.synthetic = true;
                            return self.key(ev, term);
                        }
                        GroupHit::Sub(s) => {
                            // into the sub-group: the bar shows its buttons
                            self.group = Some(g);
                            self.sub = Some(s);
                        }
                        GroupHit::Plugin(i) => self.run_action(i, term)?,
                        GroupHit::None => {
                            // not one of its keys: said, and the group stays open (Esc closes it)
                            self.toast(format!("{g} {c}: no such key"), true);
                            self.group = Some(g);
                            self.sub = sub;
                        }
                    },
                    // any other key (Enter, Tab, Up …) does nothing and the group stays open
                    _ => {
                        self.group = Some(g);
                        self.sub = sub;
                    }
                }
                return Ok(());
            }
            if let KeyCode::Char(c) = k.code
                && self.keymap.has_group(c)
                && self.group_visible(c)
                && !self.help
            {
                self.group = Some(c);
                self.sub = None;
                self.footer_off = 0;
                return Ok(());
            }
        }
        let chord = std::mem::take(&mut self.chord);
        // [keys]: a key given to an F-key action becomes that action's own F-key; an F-key whose action
        // moved elsewhere does nothing (a press of a bar button is already the action's own key)
        let mut k = k;
        let mut chord = chord;
        let was_synthetic = std::mem::take(&mut self.synthetic);
        // the F-keys are not bound by default (the commands are in the key groups); a key given in `[keys]` is
        if !was_synthetic
            && !chord
            && matches!(k.code, KeyCode::F(1..=10))
            && !self.fkeys.iter().any(|(_, ks, canon)| ks.matches(&k, false) && (ks.code != canon.code || ks.mods != canon.modifiers))
        {
            return Ok(());
        }
        if !was_synthetic {
            if let Some((_, _, canon)) = self.fkeys.iter().find(|(_, ks, _)| ks.matches(&k, chord)) {
                k = *canon;
                chord = false;
            } else if !chord
                && matches!(k.code, KeyCode::F(1..=10))
                && self.fkeys.iter().any(|(_, ks, canon)| {
                    // this F-key (Shift or not) belongs to an action that now sits on another key
                    canon.code == k.code
                        && canon.modifiers == (k.modifiers & KeyModifiers::SHIFT)
                        && (ks.chord || ks.code != canon.code || ks.mods != canon.modifiers)
                })
            {
                return Ok(());
            }
        }
        // [keys] for the other commands: a key given to one becomes the command's own key (the leader chord
        // or a plain key); a default key whose commands all moved does nothing. Letters typed into the
        // query field are not commands.
        let typing = self.searching && !chord && !k.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) && matches!(k.code, KeyCode::Char(_));
        if !typing && !was_synthetic {
            if let Some((_, _, canon)) = self.cmdkeys.iter().find(|(_, u, c)| u != c && u.matches(&k, chord)) {
                k = KeyEvent::new(canon.code, canon.mods);
                chord = canon.chord;
            } else {
                let on: Vec<_> = self.cmdkeys.iter().filter(|(_, _, c)| c.matches(&k, chord)).collect();
                if !on.is_empty() && on.iter().all(|(_, u, c)| u != c) {
                    if chord {
                        self.toast("that command is on another key (?)", true);
                    }
                    return Ok(());
                }
            }
        }
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT) && !chord;
        let shift = k.modifiers.contains(KeyModifiers::SHIFT);
        // Ctrl-c <digit>: the F-key, for a terminal (or multiplexer) that keeps the F-keys
        let fkey = |n: u8| k.code == KeyCode::F(n) || (chord && k.code == KeyCode::Char(if n == 10 { '0' } else { (b'0' + n) as char }));
        // Ctrl-h / Ctrl-l: the left / right panel (Tab: the other one)
        if ctrl && !chord && matches!(k.code, KeyCode::Char('h') | KeyCode::Char('l')) {
            let want = if k.code == KeyCode::Char('h') { 0 } else { 1 };
            if self.active == want && !self.viewer {
                // already on that panel: out of lvc that way
                leave(if want == 0 { "left" } else { "right" });
                return Ok(());
            }
            self.active = want;
            self.pv_off = 0;
            return Ok(());
        }
        // Ctrl-o: the shell under the panels
        if ctrl && !chord && k.code == KeyCode::Char('o') {
            return self.subshell(term);
        }
        // Ctrl-f: into (or out of) the query field
        if ctrl && k.code == KeyCode::Char('f') {
            self.searching = !self.searching;
            return Ok(());
        }
        // in the query field: typing filters; Enter / Esc go back to the list (Esc first clears)
        if self.searching && !chord {
            match k.code {
                KeyCode::Char(c) if !ctrl && !alt => {
                    let p = self.pm();
                    p.query.push(c);
                    p.refilter();
                    p.cursor = 0;
                    self.pv_follow();
                    return Ok(());
                }
                KeyCode::Backspace => {
                    let p = self.pm();
                    p.query.pop();
                    p.refilter();
                    self.pv_follow();
                    return Ok(());
                }
                KeyCode::Enter => {
                    self.searching = false;
                    return Ok(());
                }
                KeyCode::Esc => {
                    let p = self.pm();
                    if p.query.is_empty() {
                        self.searching = false;
                    } else {
                        p.query.clear();
                        p.refilter();
                    }
                    return Ok(());
                }
                KeyCode::Tab => self.searching = false,
                _ => {}
            }
        }
        // a user action's key (config [actions] / a plugin): before the built-ins, so it may replace one
        if let Some(i) = self.actions.iter().position(|a| a.key.as_ref().is_some_and(|ks| ks.matches(&k, chord))) {
            self.run_action(i, term)?;
            return Ok(());
        }
        // in the list: vi letters move (j / k / g / G, h / l out of / into a directory), Space marks
        if !self.searching && !ctrl && !alt && !chord {
            let handled = match k.code {
                KeyCode::Char('j') => {
                    self.pm().move_by(1);
                    true
                }
                KeyCode::Char('k') => {
                    self.pm().move_by(-1);
                    true
                }
                // vi: u takes the last operation back, R does what was taken back again
                KeyCode::Char('u') => {
                    self.undo_last();
                    true
                }
                KeyCode::Char('R') => {
                    self.redo_last();
                    true
                }
                KeyCode::Char('V') => {
                    self.toggle_visual();
                    true
                }
                KeyCode::Char(':') => {
                    self.command_line();
                    true
                }
                KeyCode::Char('G') => {
                    let n = self.p().shown.len();
                    self.pm().cursor = n.saturating_sub(1);
                    true
                }
                KeyCode::Char('h') => {
                    self.pm().up();
                    true
                }
                KeyCode::Char('l') => {
                    self.pm().enter();
                    true
                }
                KeyCode::Char(' ') => {
                    self.pm().toggle_mark();
                    self.pm().move_by(1);
                    true
                }
                KeyCode::Char('/') => {
                    self.searching = true;
                    true
                }
                KeyCode::Char('.') => {
                    let p = self.pm();
                    p.hidden = !p.hidden;
                    p.reload();
                    true
                }
                // the quick view scrolls
                // J / K: in a media preview the next / previous page or point of a video, else scroll
                KeyCode::Char('J') => {
                    if !self.seek(1) {
                        self.scroll_preview(3, false);
                    }
                    true
                }
                KeyCode::Char('K') => {
                    if !self.seek(-1) {
                        self.scroll_preview(-3, false);
                    }
                    true
                }
                _ => false,
            };
            if handled {
                self.pv_follow();
                return Ok(());
            }
        }
        // what only a directory on this machine can do
        if chord
            && self.p().remote().is_some()
            && let KeyCode::Char(c) = k.code
            && "zx;^&_`fgu".contains(c)
        {
            self.toast("that works on a folder of this machine only: oc / om / pp move files between it and the remote", true);
            return Ok(());
        }
        match k.code {
            // Shift-← / Shift-→: the line between the panels moves (the mouse drags it); the same keys as in lfz
            KeyCode::Left if shift && !chord && !self.viewer && !self.zoom => {
                self.split = self.split.saturating_sub(3).max(15);
                self.split_dirty = Some(Instant::now());
            }
            KeyCode::Right if shift && !chord && !self.viewer && !self.zoom => {
                self.split = (self.split + 3).min(85);
                self.split_dirty = Some(Instant::now());
            }
            KeyCode::Tab | KeyCode::BackTab => {
                self.active = 1 - self.active;
                self.pv_off = 0;
            }
            KeyCode::Up => self.pm().move_by(-1),
            KeyCode::Down => self.pm().move_by(1),
            // Ctrl-d / Ctrl-u: half a page — of the quick view when it is open, else of the list
            // Ctrl-e / Ctrl-y: the quick view one line, as in Neovim
            KeyCode::Char('e') if ctrl && self.quick => self.scroll_preview(1, false),
            KeyCode::Char('y') if ctrl && self.quick => self.scroll_preview(-1, false),
            KeyCode::Char('d') if ctrl && self.quick => self.scroll_preview(1, true),
            KeyCode::Char('u') if ctrl && self.quick => self.scroll_preview(-1, true),
            KeyCode::Char('d') if ctrl => self.pm().move_by((page / 2).max(1)),
            KeyCode::Char('u') if ctrl => self.pm().move_by(-(page / 2).max(1)),
            KeyCode::PageUp => self.pm().move_by(-page),
            KeyCode::PageDown => self.pm().move_by(page),
            KeyCode::Home => self.pm().cursor = 0,
            KeyCode::End => {
                let n = self.p().shown.len();
                self.pm().cursor = n.saturating_sub(1);
            }
            // Shift-Enter: leave in the folder of the choice (a terminal that tells it apart: kitty and the like)
            KeyCode::Enter if k.modifiers.contains(KeyModifiers::SHIFT) => self.cd_choice(),
            KeyCode::Enter => self.open_current(term)?,
            KeyCode::Left | KeyCode::Char('[') if chord => self.pm().back_in_history(),
            KeyCode::Right | KeyCode::Char(']') if chord => self.pm().forward_in_history(),
            KeyCode::Right => {
                self.pm().enter();
            }
            KeyCode::Left => self.pm().up(),
            KeyCode::Backspace => self.pm().up(),
            KeyCode::Esc => {
                let p = self.pm();
                if !p.query.is_empty() {
                    p.query.clear();
                    p.refilter();
                } else {
                    p.marked.clear();
                }
            }
            KeyCode::Insert => {
                self.pm().toggle_mark();
                self.pm().move_by(1);
            }
            KeyCode::Char('a') if chord => {
                let names: Vec<String> = {
                    let p = self.p();
                    p.shown.iter().map(|&i| &p.entries[i]).filter(|e| !e.is_parent()).map(|e| e.name.clone()).collect()
                };
                self.pm().marked.extend(names);
            }
            KeyCode::Char('+') if chord => self.input("Mark (glob)", "*", InputAction::Mark(true)),
            KeyCode::Char('-') if chord => self.input("Unmark (glob)", "*", InputAction::Mark(false)),
            KeyCode::Char('*') if chord => self.pm().invert_marks(),
            KeyCode::Char('h') if chord => {
                let p = self.pm();
                p.hidden = !p.hidden;
                p.reload();
            }
            KeyCode::Char('l') if chord => self.toggle_long(),
            KeyCode::Char('s') if chord => {
                let p = self.pm();
                p.sort = p.sort.next();
                p.reload();
            }
            KeyCode::Char('S') if chord => {
                let p = self.pm();
                p.reverse = !p.reverse;
                p.reload();
            }
            KeyCode::Char('H') if chord => {
                self.chord_hints = !self.chord_hints;
                self.toast(if self.chord_hints { "hints on" } else { "hints off (v H)" }, false);
            }
            KeyCode::Char('v') if chord => self.dialog = Some(Dialog::Columns { sel: 0 }),
            KeyCode::Char('n') if chord => self.new_tab(),
            KeyCode::Char('I') if chord => self.instances_menu(),
            KeyCode::Char('w') if chord => self.close_tab(),
            // a terminal that reports Shift-, / Shift-. instead of the characters < / > is understood too
            KeyCode::Char('/') if chord => {
                self.sync_browse = !self.sync_browse;
                self.toast(
                    if self.sync_browse {
                        "synchronized browsing on: the other panel follows into and out of directories"
                    } else {
                        "synchronized browsing off"
                    },
                    false,
                );
            }
            KeyCode::Char('U') if chord => self.redo_last(),
            KeyCode::Char('G') if chord => {
                // the way back to this machine that is not a disconnect: the panel returns to its last local folder, the connection stays
                // (`r c` opens it again at once, and is where it is closed)
                if self.p().remote().is_some() {
                    self.pm().leave_remote();
                    self.toast("back on this machine — the connection stays open (r c shows it, and disconnects)", false);
                } else {
                    self.toast("this panel is on this machine already", false);
                }
            }
            KeyCode::Char('R') if chord => {
                for p in &mut self.panels {
                    p.reload();
                }
                self.toast("refreshed", false);
            }
            KeyCode::Char(';') if chord => self.info(),
            KeyCode::Char('!') if chord => {
                if self.jobs.is_empty() {
                    self.toast("no operation is running", false);
                } else {
                    self.dialog = Some(Dialog::Tasks { sel: 0 });
                }
            }
            KeyCode::Char('P') if chord => self.cd_choice(),
            KeyCode::Char('T') if chord => self.notifications(),
            KeyCode::Char('M') if chord => self.play_current(),
            KeyCode::Char('A') if chord => self.open_with(),
            KeyCode::Char('C') if chord => self.dialog = Some(Dialog::Settings { tab: 0, sel: 0 }),
            KeyCode::Char('=') if chord => self.compare_panels(),
            KeyCode::Char('@') if chord => self.yank(false),
            KeyCode::Char('#') if chord => self.yank(true),
            KeyCode::Char('$') if chord => self.paste(false, false),
            KeyCode::Char('%') if chord => self.paste(true, false),
            KeyCode::Char('~') if chord => self.paste(false, true),
            KeyCode::Char('^') if chord => self.paste_links(),
            KeyCode::Char('&') if chord => self.paste_hard(),
            KeyCode::Char('_') if chord => self.paste_rename(),
            KeyCode::Char('`') if chord => self.paste_clipboard(),
            KeyCode::Char('|') if chord => self.buffer_view(),
            KeyCode::Char('\\') if chord => {
                crate::config::save_buffer(&crate::config::Buffer::default());
                self.toast("the buffer is empty", false);
            }
            KeyCode::Char(')') if chord => {
                let n = self.tabs.len();
                self.go_tab((self.tab + 1) % n);
            }
            KeyCode::Char('(') if chord => {
                let n = self.tabs.len();
                self.go_tab((self.tab + n - 1) % n);
            }
            KeyCode::Char(',') if chord && shift => self.move_tab(-1),
            KeyCode::Char('.') if chord && shift => self.move_tab(1),
            KeyCode::Char(',') if chord => self.rename_tab(),
            KeyCode::Char('<') if chord => self.move_tab(-1),
            KeyCode::Char('>') if chord => self.move_tab(1),
            KeyCode::Char('y') if chord => self.copy_paths(term, PathPart::Full)?,
            KeyCode::Char('Y') if chord => self.copy_paths(term, PathPart::Name)?,
            KeyCode::Char('D') if chord => self.copy_paths(term, PathPart::Dir)?,
            KeyCode::Char('L') if chord => self.symlink(),
            KeyCode::Char('p') if chord => {
                self.panels.swap(0, 1);
            }
            KeyCode::Char('o') if chord => {
                // the directory under the cursor (or this one) in the other panel
                let target = match self.p().current() {
                    Some(e) if e.is_dir() && !e.is_parent() => self.p().current_path(),
                    _ => self.p().dir().map(Path::to_path_buf),
                };
                if let Some(t) = target {
                    let o = 1 - self.active;
                    self.panels[o].go(Place::Dir(t));
                }
            }
            KeyCode::Char('i') if chord => self.same_place(),
            KeyCode::Char('V') if chord => {
                if self.pcur().is_some_and(|p| p.is_file()) || self.p().remote().is_some() {
                    self.viewer = true;
                    self.pv_off = 0;
                    self.plug_skip = 0;
                } else {
                    self.toast("nothing to view here: put the cursor on a file", false);
                }
            }
            KeyCode::Char('Z') if chord => {
                self.zoom = !self.zoom;
                self.toast(if self.zoom { "zoomed: this panel has the whole screen (vz again, or Tab to the other)" } else { "two panels again" }, false);
            }
            KeyCode::Char('r') if chord && self.p().is_trash() => self.restore(),
            KeyCode::Char('e') if chord && self.p().is_trash() => {
                self.dialog = Some(Dialog::Confirm {
                    title: "Empty the trash".into(),
                    lines: vec![format!("Delete all {} item(s) in the trash for good?", crate::trash::list().len())],
                    action: ConfirmAction::EmptyTrash,
                });
            }
            KeyCode::Char('r') if chord => {
                for p in &mut self.panels {
                    p.reload();
                }
            }
            KeyCode::Char('t') if chord => {
                if self.p().is_trash() {
                    self.pm().back_in_history();
                } else {
                    self.pm().go(Place::Trash);
                }
            }
            KeyCode::Char('f') if chord => self.find(term, false)?,
            KeyCode::Char('g') if chord => self.find(term, true)?,
            KeyCode::Char('c') if chord => {
                let d = self.p().dir().map(fsx::tilde).unwrap_or_default();
                self.input("Go to directory", &d, InputAction::Goto)
            }
            KeyCode::Char('x') if chord => self.command_line(),
            KeyCode::Char('{') if chord => self.subshell(term)?,
            KeyCode::Char('u') if chord => self.undo_last(),
            KeyCode::Char('m') if chord => self.chmod(),
            KeyCode::Char('O') if chord => self.chown(),
            KeyCode::Char('b') if chord => self.bookmarks(),
            KeyCode::Char('B') if chord => self.bookmark_add(),
            KeyCode::Char('W') if chord => self.bookmark_delete_list(),
            KeyCode::Char('X') if chord => self.retarget(),
            KeyCode::Char('N') if chord => self.bookmark_rename_list(),
            KeyCode::Char('e') if chord => self.extract(),
            KeyCode::Char('z') if chord => self.compress(),
            KeyCode::Char('q') if chord => self.quit = true,
            KeyCode::F(10) => self.quit = true,
            KeyCode::F(1) => {
                self.help = true;
                self.help_sel = 0;
                self.help_off = 0;
            }
            KeyCode::Char('?') if chord => {
                self.help = true;
                self.help_sel = 0;
                self.help_off = 0;
            }
            _ if fkey(9) => self.action_menu(),
            _ if fkey(2) => {
                self.toggle_quick();
            }
            _ if fkey(6) => self.edit_current(term)?,
            _ if fkey(3) => self.copy_move(false),
            // in the trash F5 (move) moves back: restore
            _ if fkey(5) && self.p().is_trash() => self.restore(),
            _ if fkey(5) => self.copy_move(true),
            _ if fkey(4) => {
                if self.p().marked.len() > 1 {
                    self.bulk_rename(term)?;
                } else {
                    self.rename();
                }
            }
            _ if fkey(7) => self.new_file(),
            // F8 / Delete: as the config says (the trash); with Shift: for good
            _ if fkey(8) || k.code == KeyCode::Delete => {
                let direct = (shift && k.code == KeyCode::F(8)) || self.cfg.delete == Delete::Direct;
                self.delete(direct);
            }
            _ if chord => self.toast("no such command (? lists them)", true),
            _ => {}
        }
        self.pv_follow();
        Ok(())
    }
}
