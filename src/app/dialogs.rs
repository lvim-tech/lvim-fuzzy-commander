//! The dialogs: their keys (`dialog_key`), what an answer does (`submit`), and the name a bulk operation resolves.

use super::*;

impl App {
    pub(super) fn dialog_key(&mut self, k: KeyEvent, term: &mut Term) -> std::io::Result<()> {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let Some(d) = self.dialog.take() else {
            return Ok(());
        };
        match d {
            Dialog::Message { .. } | Dialog::Info { .. } => {} // any key closes it
            Dialog::Form { mut spec, mut vals, mut focus, mut open, from } => {
                spec.note.clear();
                let vis = form_visible(&spec, &vals);
                let rows = vis.len() + 2;
                let (ok, cancel) = (vis.len(), vis.len() + 1);
                let field = |focus: usize| vis.get(focus).map(|&i| spec.fields[i].clone());
                let mut keep = true;
                let mut submit = false;
                if let Some(mut list) = open.take() {
                    // a drop-down is open: ↑ ↓ move, typing filters, Enter picks, Esc closes it
                    let m = list.matches();
                    match k.code {
                        KeyCode::Esc => {}
                        KeyCode::Enter => {
                            if let Some(&i) = m.get(list.sel)
                                && let Some(f) = field(focus)
                            {
                                vals.insert(f.id.clone(), list.items[i].1.clone());
                            }
                        }
                        KeyCode::Down | KeyCode::Tab => {
                            list.sel = (list.sel + 1).min(m.len().saturating_sub(1));
                            open = Some(list);
                        }
                        KeyCode::Char('n') if ctrl => {
                            list.sel = (list.sel + 1).min(m.len().saturating_sub(1));
                            open = Some(list);
                        }
                        KeyCode::Up | KeyCode::BackTab => {
                            list.sel = list.sel.saturating_sub(1);
                            open = Some(list);
                        }
                        KeyCode::Char('p') if ctrl => {
                            list.sel = list.sel.saturating_sub(1);
                            open = Some(list);
                        }
                        KeyCode::Backspace => {
                            list.query.pop();
                            list.sel = 0;
                            open = Some(list);
                        }
                        KeyCode::Char(c) if !ctrl => {
                            list.query.push(c);
                            list.sel = 0;
                            open = Some(list);
                        }
                        _ => open = Some(list),
                    }
                } else {
                    let cur = field(focus);
                    match k.code {
                        KeyCode::Esc => keep = false,
                        KeyCode::Tab | KeyCode::Down => focus = (focus + 1) % rows,
                        KeyCode::BackTab | KeyCode::Up => focus = (focus + rows - 1) % rows,
                        // a choice: ← → go round, Enter opens the list of all of them
                        KeyCode::Left | KeyCode::Right if cur.as_ref().is_some_and(|f| f.choice && !f.locked) => {
                            let f = cur.expect("checked");
                            let n = f.options.len().max(1);
                            let at = f.options.iter().position(|(_, v)| Some(v) == vals.get(&f.id)).unwrap_or(0);
                            let to = if k.code == KeyCode::Left { (at + n - 1) % n } else { (at + 1) % n };
                            if let Some((_, v)) = f.options.get(to) {
                                vals.insert(f.id.clone(), v.clone());
                            }
                        }
                        KeyCode::Enter | KeyCode::Char(' ') if cur.as_ref().is_some_and(|f| f.choice && !f.locked) => {
                            let f = cur.expect("checked");
                            let items: Vec<(String, String)> = f.options.clone();
                            let sel = items.iter().position(|(_, v)| Some(v) == vals.get(&f.id)).unwrap_or(0);
                            open = Some(SiteList { items, sel, query: String::new() });
                        }
                        // a field that has suggestions: Enter opens them (typing in the field is allowed too)
                        KeyCode::Enter if cur.as_ref().is_some_and(|f| !f.choice && (!f.suggest.is_empty() || !f.suggest_empty.is_empty())) => {
                            let f = cur.expect("checked");
                            if f.suggest.is_empty() {
                                self.toast(f.suggest_empty.clone(), false);
                            } else {
                                let items = f.suggest.clone();
                                let at = vals.get(&f.id).cloned().unwrap_or_default();
                                let sel = items.iter().position(|(_, v)| *v == at).unwrap_or(0);
                                open = Some(SiteList { items, sel, query: String::new() });
                            }
                        }
                        KeyCode::Enter if focus == cancel => keep = false,
                        KeyCode::Enter if focus == ok => submit = true,
                        KeyCode::Enter => focus = (focus + 1) % rows,
                        KeyCode::Backspace if cur.as_ref().is_some_and(|f| !f.choice && !f.locked) => {
                            vals.entry(cur.expect("checked").id).or_default().pop();
                        }
                        KeyCode::Char('u') if ctrl && cur.as_ref().is_some_and(|f| !f.choice && !f.locked) => {
                            vals.insert(cur.expect("checked").id, String::new());
                        }
                        KeyCode::Char(c) if !ctrl && cur.as_ref().is_some_and(|f| !f.choice && !f.locked) => {
                            vals.entry(cur.expect("checked").id).or_default().push(c);
                        }
                        _ => {}
                    }
                }
                if submit {
                    // OK: the plugin gets the values of the fields that show (it answers with the same form and a note, or with what it did)
                    let mut m = serde_json::Map::new();
                    for &i in &vis {
                        let f = &spec.fields[i];
                        m.insert(f.id.clone(), vals.get(&f.id).map(|v| v.trim().to_string()).unwrap_or_default().into());
                    }
                    let arg = serde_json::Value::Object(m).to_string();
                    let call = PluginCall { plugin: from.plugin.clone(), call: spec.then.clone(), data: spec.data.clone() };
                    self.plugin_call(&call, Some(&arg));
                } else if keep {
                    // the fields that show may have changed (another kind chosen): the focus stays on a line that is there
                    let n = form_visible(&spec, &vals).len() + 2;
                    self.dialog = Some(Dialog::Form { spec, vals, focus: focus.min(n - 1), open, from });
                }
            }
            Dialog::Tasks { mut sel } => {
                let n = self.jobs.len();
                match k.code {
                    KeyCode::Esc | KeyCode::Char('q') | KeyCode::Enter => {}
                    KeyCode::Up | KeyCode::Char('k') => {
                        sel = sel.saturating_sub(1);
                        self.dialog = Some(Dialog::Tasks { sel });
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        sel = (sel + 1).min(n.saturating_sub(1));
                        self.dialog = Some(Dialog::Tasks { sel });
                    }
                    KeyCode::Char('x') | KeyCode::Delete => {
                        if let Some(rj) = self.jobs.get(sel) {
                            rj.job.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                        }
                        self.dialog = Some(Dialog::Tasks { sel });
                    }
                    _ => self.dialog = Some(Dialog::Tasks { sel }),
                }
            }
            Dialog::Pick { title, items, cells, mut query, mut sel, mut typing } => {
                let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
                let shown = pick_filter(&items, &query);
                if typing {
                    match k.code {
                        // Esc / Enter: stop typing, the filter stays
                        KeyCode::Esc | KeyCode::Enter => typing = false,
                        KeyCode::Backspace => {
                            query.pop();
                            sel = 0;
                        }
                        KeyCode::Char('u') if ctrl => {
                            query.clear();
                            sel = 0;
                        }
                        KeyCode::Up => sel = sel.saturating_sub(1),
                        KeyCode::Down => sel += 1,
                        KeyCode::Char(c) if !ctrl => {
                            query.push(c);
                            sel = 0;
                        }
                        _ => {}
                    }
                } else {
                    match k.code {
                        KeyCode::Esc | KeyCode::Char('q') => return Ok(()),
                        KeyCode::Enter => {
                            if let Some(&i) = shown.get(sel) {
                                let it = items[i].1.clone();
                                self.menu_pick(it, term)?;
                            }
                            return Ok(());
                        }
                        KeyCode::Char('/') => typing = true,
                        KeyCode::Char('f') if ctrl => typing = true,
                        KeyCode::Up | KeyCode::Char('k') => sel = sel.saturating_sub(1),
                        KeyCode::Down | KeyCode::Char('j') => sel += 1,
                        KeyCode::Home | KeyCode::Char('g') => sel = 0,
                        KeyCode::End | KeyCode::Char('G') => sel = usize::MAX,
                        // the keys of the item (`o` other panel, `d` delete, `r` rename for a bookmark)
                        KeyCode::Char(c) if !ctrl => {
                            if let Some(&i) = shown.get(sel) {
                                let it = items[i].1.clone();
                                if self.menu_key(&it, c) {
                                    return Ok(());
                                }
                            }
                        }
                        _ => {}
                    }
                }
                let n = pick_filter(&items, &query).len();
                sel = sel.min(n.saturating_sub(1));
                self.dialog = Some(Dialog::Pick { title, items, cells, query, sel, typing });
            }
            Dialog::Menu { title, items, mut sel } => match k.code {
                KeyCode::Esc => {}
                KeyCode::Enter => {
                    if let Some((_, it)) = items.get(sel) {
                        let it = it.clone();
                        self.menu_pick(it, term)?;
                    }
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    sel = sel.saturating_sub(1);
                    self.dialog = Some(Dialog::Menu { title, items, sel });
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    sel = (sel + 1).min(items.len().saturating_sub(1));
                    self.dialog = Some(Dialog::Menu { title, items, sel });
                }
                KeyCode::Home | KeyCode::Char('g') => {
                    self.dialog = Some(Dialog::Menu { title, items, sel: 0 });
                }
                KeyCode::End | KeyCode::Char('G') => {
                    let last = items.len().saturating_sub(1);
                    self.dialog = Some(Dialog::Menu { title, items, sel: last });
                }
                KeyCode::Char('q') => {}
                KeyCode::Char(c) => {
                    let it = items.get(sel).map(|(_, it)| it.clone());
                    // a git list has keys of its own (d delete, n new, a apply, v show); the list stays if the key is not one of them
                    let taken = it.is_some_and(|it| self.menu_key(&it, c));
                    if !taken {
                        self.dialog = Some(Dialog::Menu { title, items, sel });
                    }
                }
                _ => self.dialog = Some(Dialog::Menu { title, items, sel }),
            },
            Dialog::Conflict { target, answer } => {
                let pick = match k.code {
                    KeyCode::Char('o') => Some((Conflict::Overwrite, false)),
                    KeyCode::Char('O') => Some((Conflict::Overwrite, true)),
                    KeyCode::Char('s') => Some((Conflict::Skip, false)),
                    KeyCode::Char('S') => Some((Conflict::Skip, true)),
                    KeyCode::Char('r') => Some((Conflict::Rename, false)),
                    KeyCode::Char('R') => Some((Conflict::Rename, true)),
                    KeyCode::Char('c') | KeyCode::Esc => Some((Conflict::Cancel, true)),
                    _ => None,
                };
                match pick {
                    Some(a) => {
                        let _ = answer.send(a);
                    }
                    None => self.dialog = Some(Dialog::Conflict { target, answer }),
                }
            }
            Dialog::Confirm { title, lines, action } => match k.code {
                KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => self.confirmed(action),
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {}
                _ => self.dialog = Some(Dialog::Confirm { title, lines, action }),
            },
            Dialog::Columns { mut sel } => {
                let n = self.cols.list.len().max(1);
                let shift = k.modifiers.contains(KeyModifiers::SHIFT);
                match k.code {
                    KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') => return Ok(()),
                    // J / K (or Shift with the arrows, < >): the column moves in the order, and the cursor with it
                    KeyCode::Char('J') | KeyCode::Char('>') => {
                        sel = self.cols.move_by(sel, 1);
                        self.save_state();
                    }
                    KeyCode::Char('K') | KeyCode::Char('<') => {
                        sel = self.cols.move_by(sel, -1);
                        self.save_state();
                    }
                    KeyCode::Down if shift => {
                        sel = self.cols.move_by(sel, 1);
                        self.save_state();
                    }
                    KeyCode::Up if shift => {
                        sel = self.cols.move_by(sel, -1);
                        self.save_state();
                    }
                    // [ / ]: the column becomes more / less important (what stays when the width runs out; the order drawn stays)
                    KeyCode::Char('[') | KeyCode::Char(']') => {
                        if let Some((key, _)) = self.cols.list.get(sel).cloned() {
                            let d = if k.code == KeyCode::Char('[') { -1 } else { 1 };
                            if self.cols.rank_move(&key, d) {
                                self.save_state();
                            }
                        }
                    }
                    KeyCode::Char('j') | KeyCode::Down | KeyCode::Tab => sel = (sel + 1) % n,
                    KeyCode::Char('k') | KeyCode::Up | KeyCode::BackTab => sel = (sel + n - 1) % n,
                    KeyCode::Char(' ') | KeyCode::Char('x') => {
                        if let Some((key, on)) = self.cols.list.get(sel).cloned() {
                            self.cols.set(&key, !on);
                            self.save_state();
                            // a plugin's column that was off is asked for now
                            for p in &mut self.panels {
                                p.cells_want = true;
                            }
                        }
                    }
                    _ => {}
                }
                self.dialog = Some(Dialog::Columns { sel });
            }
            Dialog::Settings { mut tab, mut sel } => {
                let rows: Vec<&crate::config::Def> = crate::config::DEFS.iter().filter(|d| d.tab == tab).collect();
                let n = rows.len().max(1);
                let tabs = crate::config::TABS.len();
                match k.code {
                    KeyCode::Esc | KeyCode::Char('q') => return Ok(()),
                    KeyCode::Char('j') | KeyCode::Down => sel = (sel + 1) % n,
                    KeyCode::Char('k') | KeyCode::Up => sel = (sel + n - 1) % n,
                    // the tabs
                    // (a terminal that reports keys with the keyboard protocol may send Shift-Tab as a Tab with Shift)
                    KeyCode::BackTab | KeyCode::Char('[') => {
                        tab = (tab + tabs - 1) % tabs;
                        sel = 0;
                    }
                    KeyCode::Tab if k.modifiers.contains(KeyModifiers::SHIFT) => {
                        tab = (tab + tabs - 1) % tabs;
                        sel = 0;
                    }
                    KeyCode::Tab | KeyCode::Char(']') => {
                        tab = (tab + 1) % tabs;
                        sel = 0;
                    }
                    KeyCode::Char(c) if c.is_ascii_digit() && (1..=tabs).contains(&(c as usize - '0' as usize)) => {
                        tab = c as usize - '1' as usize;
                        sel = 0;
                    }
                    KeyCode::Char(' ') | KeyCode::Char('x') | KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => {
                        if let Some(d) = rows.get(sel) {
                            self.settings_change(d.id, 1);
                        }
                    }
                    KeyCode::Left | KeyCode::Char('h') => {
                        if let Some(d) = rows.get(sel) {
                            self.settings_change(d.id, -1);
                        }
                    }
                    _ => {}
                }
                self.dialog = Some(Dialog::Settings { tab, sel });
            }
            Dialog::Owner { paths, users, groups, mut user, mut group, mut members, remote, mut focus, mut open } => {
                // row 0 is the group, row 1 the user: the user list holds only the people of the chosen group
                let matches = |f: usize, q: &str, members: &[String]| -> Vec<usize> {
                    let q = q.to_lowercase();
                    let list = if f == 0 { &groups } else { &users };
                    list.iter().enumerate().filter(|(_, n)| n.to_lowercase().contains(&q) && (f == 0 || members.contains(n))).map(|(i, _)| i).collect()
                };
                if let Some((mut q, mut sel)) = open.take() {
                    // a drop-down is open: j / k (↑ ↓, Ctrl-n / Ctrl-p) move, typing filters, Enter picks
                    let m = matches(focus, &q, &members);
                    match k.code {
                        KeyCode::Esc => {}
                        KeyCode::Enter => {
                            if let Some(&i) = m.get(sel) {
                                if focus == 0 {
                                    group = i;
                                    members = match &remote {
                                        Some(ids) => ids.members(&groups[group]),
                                        None => fsx::group_members(&groups[group]),
                                    };
                                    // the group decides the user: the one chosen stays only if the group has him,
                                    // else the first person of the group
                                    if !members.contains(&users[user])
                                        && let Some(first) = users.iter().position(|u| members.contains(u))
                                    {
                                        user = first;
                                    }
                                } else {
                                    user = i;
                                }
                            }
                        }
                        KeyCode::Down | KeyCode::Tab => {
                            sel = (sel + 1).min(m.len().saturating_sub(1));
                            open = Some((q, sel));
                        }
                        KeyCode::Char('n') | KeyCode::Char('j') if ctrl => {
                            sel = (sel + 1).min(m.len().saturating_sub(1));
                            open = Some((q, sel));
                        }
                        KeyCode::Up | KeyCode::BackTab => {
                            sel = sel.saturating_sub(1);
                            open = Some((q, sel));
                        }
                        KeyCode::Char('p') | KeyCode::Char('k') if ctrl => {
                            sel = sel.saturating_sub(1);
                            open = Some((q, sel));
                        }
                        KeyCode::Backspace => {
                            q.pop();
                            open = Some((q, 0));
                        }
                        KeyCode::Char(c) if !ctrl => {
                            q.push(c);
                            open = Some((q, 0));
                        }
                        _ => open = Some((q, sel)),
                    }
                } else {
                    match k.code {
                        KeyCode::Esc => return Ok(()),
                        KeyCode::Tab | KeyCode::Down | KeyCode::Char('j') => focus = (focus + 1) % 4,
                        KeyCode::BackTab | KeyCode::Up | KeyCode::Char('k') => focus = (focus + 3) % 4,
                        KeyCode::Right | KeyCode::Char('l') if focus == 2 => focus = 3,
                        KeyCode::Left | KeyCode::Char('h') if focus == 3 => focus = 2,
                        KeyCode::Enter | KeyCode::Char(' ') if focus < 2 => {
                            // open on the current choice
                            // the selected row is the current choice among what the drop-down lists
                            let cur = if focus == 0 { group } else { user };
                            let at = matches(focus, "", &members).iter().position(|&i| i == cur).unwrap_or(0);
                            open = Some((String::new(), at));
                        }
                        KeyCode::Enter | KeyCode::Char(' ') if focus == 2 => {
                            let spec = format!("{}:{}", users[user], groups[group]);
                            let act = match &remote {
                                Some(ids) => InputAction::RemoteChown {
                                    remote: ids.remote.clone(),
                                    paths: paths.iter().map(|p| p.to_string_lossy().into_owned()).collect(),
                                },
                                None => InputAction::Chown(paths),
                            };
                            return self.submit(act, spec, term);
                        }
                        KeyCode::Enter | KeyCode::Char(' ') => return Ok(()),
                        _ => {}
                    }
                }
                self.dialog = Some(Dialog::Owner { paths, users, groups, user, group, members, remote, focus, open });
            }
            Dialog::Mode { paths, remote, mut value, mut cur, base, is_dir, mut bits, mut focus } => {
                let chars: Vec<char> = value.chars().collect();
                let mut edited = false;
                match k.code {
                    KeyCode::Esc => return Ok(()),
                    KeyCode::Enter => {
                        let act = match remote {
                            Some(r) => InputAction::RemoteChmod { remote: r, paths: paths.iter().map(|p| p.to_string_lossy().into_owned()).collect() },
                            None => InputAction::Chmod(paths),
                        };
                        return self.submit(act, value, term);
                    }
                    KeyCode::Tab => focus = (focus + 1) % 13,
                    KeyCode::BackTab => focus = (focus + 12) % 13,
                    // the ticks: a 3 × 3 grid (owner / group / others × r w x), then the special row
                    KeyCode::Down | KeyCode::Char('j') if focus > 0 || k.code == KeyCode::Down => {
                        focus = match focus {
                            0 => 1,
                            1..=6 => focus + 3,
                            7..=9 => focus + 3,
                            f => f,
                        }
                    }
                    KeyCode::Up | KeyCode::Char('k') if focus > 0 => {
                        focus = match focus {
                            1..=3 => 0,
                            f => f - 3,
                        }
                    }
                    KeyCode::Right | KeyCode::Char('l') if focus > 0 => {
                        if focus % 3 != 0 {
                            focus += 1;
                        }
                    }
                    KeyCode::Left | KeyCode::Char('h') if focus > 0 => {
                        if focus % 3 != 1 {
                            focus -= 1;
                        }
                    }
                    KeyCode::Char(' ') | KeyCode::Char('x') if focus > 0 => {
                        bits ^= MODE_BITS[focus - 1];
                        value = format!("{bits:o}");
                        cur = value.chars().count();
                    }
                    // the field: typing (the ticks follow when it reads as a mode)
                    KeyCode::Char('u') if ctrl && focus == 0 => {
                        value.clear();
                        cur = 0;
                        edited = true;
                    }
                    KeyCode::Backspace if focus == 0 && cur > 0 => {
                        let mut c = chars.clone();
                        c.remove(cur - 1);
                        cur -= 1;
                        value = c.into_iter().collect();
                        edited = true;
                    }
                    KeyCode::Delete if focus == 0 && cur < chars.len() => {
                        let mut c = chars.clone();
                        c.remove(cur);
                        value = c.into_iter().collect();
                        edited = true;
                    }
                    KeyCode::Left if focus == 0 => cur = cur.saturating_sub(1),
                    KeyCode::Right if focus == 0 => cur = (cur + 1).min(chars.len()),
                    KeyCode::Home if focus == 0 => cur = 0,
                    KeyCode::End if focus == 0 => cur = chars.len(),
                    KeyCode::Char(c) if focus == 0 && !ctrl => {
                        let mut v = chars.clone();
                        v.insert(cur, c);
                        cur += 1;
                        value = v.into_iter().collect();
                        edited = true;
                    }
                    _ => {}
                }
                if edited && let Ok(m) = fsx::parse_mode(&value, base, is_dir) {
                    bits = m;
                }
                self.dialog = Some(Dialog::Mode { paths, remote, value, cur, base, is_dir, bits, focus });
            }
            Dialog::Input { title, mut value, mut cur, action } => {
                let chars: Vec<char> = value.chars().collect();
                let mut action = action;
                let mut title = title;
                if k.code != KeyCode::Tab {
                    self.comp = None;
                }
                match k.code {
                    KeyCode::Tab if matches!(action, InputAction::Shell) => {
                        let at_cursor = chars.len().min(cur);
                        let (start, len, text) = match self.comp.as_mut() {
                            // Tab again: the next candidate
                            Some(c) if !c.cands.is_empty() => {
                                let i = c.idx.map(|i| (i + 1) % c.cands.len()).unwrap_or(0);
                                c.idx = Some(i);
                                (c.start, c.len, Some(c.cands[i].clone()))
                            }
                            _ => {
                                let dir = self.p().dir().map(Path::to_path_buf).unwrap_or_else(fsx::home);
                                let before: String = chars[..at_cursor].iter().collect();
                                let (bstart, cands) = crate::complete::candidates(&before, &dir);
                                let start = before[..bstart].chars().count();
                                let typed = at_cursor - start;
                                match cands.len() {
                                    0 => (start, typed, None),
                                    1 => {
                                        let mut t = cands[0].clone();
                                        if !t.ends_with('/') {
                                            t.push(' ');
                                        }
                                        (start, typed, Some(t))
                                    }
                                    _ => {
                                        let cp = crate::complete::common_prefix(&cands);
                                        let grew = cp.chars().count() > typed;
                                        let shown = if grew { Some(cp.clone()) } else { None };
                                        self.comp = Some(Comp { start, cands, idx: None, len: if grew { cp.chars().count() } else { typed } });
                                        (start, typed, shown)
                                    }
                                }
                            }
                        };
                        if let Some(t) = text {
                            let n = t.chars().count();
                            let mut v: Vec<char> = chars[..start].to_vec();
                            v.extend(t.chars());
                            v.extend(chars[(start + len).min(chars.len())..].iter());
                            value = v.into_iter().collect();
                            cur = start + n;
                            if let Some(c) = self.comp.as_mut() {
                                c.len = n;
                            }
                        }
                    }
                    KeyCode::Esc => return Ok(()),
                    KeyCode::Enter => return self.submit(action, value, term),
                    KeyCode::Tab if matches!(action, InputAction::Symlink { .. }) => {
                        if let InputAction::Symlink { relative, targets, .. } = &mut action {
                            *relative = !*relative;
                            title = symlink_title(targets.len(), *relative);
                        }
                    }
                    KeyCode::Up | KeyCode::Down if matches!(action, InputAction::Shell) => {
                        let n = self.shell_history.len();
                        self.hist_at = if k.code == KeyCode::Up { self.hist_at.saturating_sub(1) } else { (self.hist_at + 1).min(n) };
                        value = self.shell_history.get(self.hist_at).cloned().unwrap_or_default();
                        cur = value.chars().count();
                    }
                    KeyCode::Char('u') if ctrl => {
                        value.clear();
                        cur = 0;
                    }
                    KeyCode::Char('w') if ctrl => {
                        let before: String = chars[..cur].iter().collect();
                        let t = before.trim_end();
                        let keep = t.rfind(['/', ' ']).map(|i| i + 1).unwrap_or(0);
                        let kept: String = t[..keep].to_string();
                        let after: String = chars[cur..].iter().collect();
                        cur = kept.chars().count();
                        value = kept + &after;
                    }
                    KeyCode::Backspace if cur > 0 => {
                        let mut c = chars.clone();
                        c.remove(cur - 1);
                        cur -= 1;
                        value = c.into_iter().collect();
                    }
                    KeyCode::Delete if cur < chars.len() => {
                        let mut c = chars.clone();
                        c.remove(cur);
                        value = c.into_iter().collect();
                    }
                    KeyCode::Left => cur = cur.saturating_sub(1),
                    KeyCode::Right => cur = (cur + 1).min(chars.len()),
                    KeyCode::Home => cur = 0,
                    KeyCode::Char('a') if ctrl => cur = 0,
                    KeyCode::End => cur = chars.len(),
                    KeyCode::Char('e') if ctrl => cur = chars.len(),
                    KeyCode::Char(c) if !ctrl => {
                        let mut v = chars.clone();
                        v.insert(cur, c);
                        cur += 1;
                        value = v.into_iter().collect();
                    }
                    _ => {}
                }
                self.dialog = Some(Dialog::Input { title, value, cur, action });
            }
        }
        Ok(())
    }

    /// `~` and relative paths (to the active panel's directory) resolved.
    /// A copy / move target may end in a rename mask (`~/out/*.md`, `**.bak`): the directory and the mask.
    pub(super) fn split_mask(&self, value: &str) -> (PathBuf, Option<String>) {
        let v = value.trim();
        let (dir, last) = match v.rfind('/') {
            Some(i) => (&v[..=i], &v[i + 1..]),
            None => ("", v),
        };
        if !last.contains('*') {
            return (self.resolve(v), None);
        }
        let dest = if dir.is_empty() { self.other().dir().map(Path::to_path_buf).unwrap_or_else(|| self.resolve(".")) } else { self.resolve(dir) };
        (dest, Some(last.to_string()))
    }

    pub(super) fn resolve(&self, s: &str) -> PathBuf {
        let s = s.trim();
        let p = if s == "~" {
            fsx::home()
        } else if let Some(r) = s.strip_prefix("~/") {
            fsx::home().join(r)
        } else {
            PathBuf::from(s)
        };
        if p.is_absolute() { p } else { self.p().dir().unwrap_or(Path::new("/")).join(p) }
    }

    pub(super) fn submit(&mut self, action: InputAction, value: String, term: &mut Term) -> std::io::Result<()> {
        match action {
            InputAction::Plugin(c) => self.plugin_call(&c, Some(&value)),
            InputAction::Mkdir => {
                if value.trim().is_empty() {
                    return Ok(());
                }
                let p = self.resolve(&value);
                let existed = p.exists();
                match std::fs::create_dir_all(&p) {
                    Ok(()) => {
                        if !existed {
                            self.redo.clear();
                            self.redo.clear();
                            self.undo.push(vec![ops::Undo::Created(p.clone())]);
                        }
                        self.pm().reload();
                        if let Some(n) = p.file_name() {
                            let n = n.to_string_lossy().into_owned();
                            self.pm().select_name(&n);
                        }
                    }
                    Err(e) => self.toast(format!("{}: {e}", p.display()), true),
                }
            }
            InputAction::RemoteChmod { remote, paths } => {
                if let Err(e) = fsx::parse_mode(value.trim(), 0o644, false) {
                    self.toast(e, true);
                    return Ok(());
                }
                // octal, or symbolic against each item's own mode (the listing has it)
                let modes: std::collections::HashMap<String, (u32, bool)> = {
                    let p = self.p();
                    p.entries.iter().filter_map(|e| p.remote_path_of(e).map(|rp| (rp, (e.mode & 0o7777, e.is_dir())))).collect()
                };
                let mut steps = Vec::new();
                for path in &paths {
                    let (cur, dir) = modes.get(path).copied().unwrap_or((0o644, false));
                    match fsx::parse_mode(value.trim(), cur, dir) {
                        Ok(m) => steps.push(vec!["chmod".to_string(), remote.clone(), path.clone(), format!("{:o}", m & 0o7777)]),
                        Err(e) => {
                            self.toast(e, true);
                            return Ok(());
                        }
                    }
                }
                self.remote_job(JobKind::Copy, format!("mode {}", value.trim()), steps, None);
            }
            InputAction::RemoteChown { remote, paths } => {
                let (user, group) = value.split_once(':').unwrap_or((value.as_str(), ""));
                let steps = paths.iter().map(|p| vec!["chown".to_string(), remote.clone(), p.clone(), user.to_string(), group.to_string()]).collect();
                self.remote_job(JobKind::Copy, format!("owner {value}"), steps, None);
            }
            InputAction::Retarget { path } => {
                let target = value.trim().to_string();
                if target.is_empty() {
                    return Ok(());
                }
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let tmp = path.with_file_name(format!(".{name}.lvc-{}", std::process::id()));
                let _ = std::fs::remove_file(&tmp);
                let r = std::os::unix::fs::symlink(&target, &tmp).and_then(|_| std::fs::rename(&tmp, &path));
                match r {
                    Ok(()) => {
                        // a target that is not there is allowed (a link may be made before what it points to), but said
                        let base = path.parent().unwrap_or(Path::new("/"));
                        let there = base.join(&target).exists() || Path::new(&target).exists();
                        self.toast(if there { format!("{name} → {target}") } else { format!("{name} → {target} (not there yet)") }, false);
                        self.pm().reload();
                    }
                    Err(e) => {
                        let _ = std::fs::remove_file(&tmp);
                        self.toast(format!("{name}: {e}"), true);
                    }
                }
            }
            InputAction::RemoteRetarget { remote, path } => {
                let target = value.trim().to_string();
                if target.is_empty() {
                    return Ok(());
                }
                let name = path.rsplit('/').next().unwrap_or("").to_string();
                // the link is removed and made again there (a server has no way to change one in place)
                self.remote_job(JobKind::Copy, name, vec![vec!["rm".into(), remote.clone(), path.clone()], vec!["symlink".into(), remote, path, target]], None);
            }
            InputAction::RemoteLink { remote, dir, target } => {
                let name = value.trim();
                if name.is_empty() || name.contains('/') {
                    self.toast("a name, without /", true);
                    return Ok(());
                }
                let path = crate::panel::remote_join(&dir, name);
                self.remote_job(JobKind::Copy, name.to_string(), vec![vec!["symlink".into(), remote, path, target]], None);
            }
            InputAction::RemoteNew { remote, dir } => {
                let name = value.trim();
                if name.is_empty() {
                    return Ok(());
                }
                let path = crate::panel::remote_join(&dir, name.trim_end_matches('/'));
                let verb = if name.ends_with('/') { "mkdir" } else { "touch" };
                self.remote_job(JobKind::Copy, name.trim_end_matches('/').to_string(), vec![vec![verb.into(), remote, path]], None);
            }
            InputAction::RemoteRename { remote, path } => {
                let name = value.trim();
                if name.is_empty() || name.contains('/') {
                    self.toast("a name, without /", true);
                    return Ok(());
                }
                let to = match crate::panel::remote_parent(&path) {
                    Some(parent) => crate::panel::remote_join(&parent, name),
                    None => name.to_string(),
                };
                self.remote_job(JobKind::Move, name.to_string(), vec![vec!["mv".into(), remote, path, to]], None);
            }
            InputAction::NewFile if value.trim().ends_with('/') => {
                return self.submit(InputAction::Mkdir, value.trim().trim_end_matches('/').to_string() + "/", term);
            }
            InputAction::NewFile => {
                if value.trim().is_empty() {
                    return Ok(());
                }
                let p = self.resolve(&value);
                if p.symlink_metadata().is_ok() {
                    self.toast(format!("{} exists", p.display()), true);
                    return Ok(());
                }
                if let Some(parent) = p.parent()
                    && let Err(e) = std::fs::create_dir_all(parent)
                {
                    self.toast(format!("{}: {e}", parent.display()), true);
                    return Ok(());
                }
                match std::fs::OpenOptions::new().write(true).create_new(true).open(&p) {
                    Ok(_) => {
                        self.redo.clear();
                        self.undo.push(vec![ops::Undo::Created(p.clone())]);
                        // a name with a directory part: the panel goes there, on the new file
                        if let Some(parent) = p.parent()
                            && self.p().dir() != Some(parent)
                        {
                            self.pm().go(Place::Dir(parent.to_path_buf()));
                        } else {
                            self.pm().reload();
                        }
                        if let Some(n) = p.file_name() {
                            let n = n.to_string_lossy().into_owned();
                            self.pm().select_name(&n);
                        }
                    }
                    Err(e) => self.toast(format!("{}: {e}", p.display()), true),
                }
            }
            InputAction::Rename(from) => {
                let to = from.with_file_name(value.trim());
                if to == from || value.trim().is_empty() {
                    return Ok(());
                }
                if to.symlink_metadata().is_ok() {
                    self.toast(format!("{} exists", to.display()), true);
                    return Ok(());
                }
                match std::fs::rename(&from, &to) {
                    Ok(()) => {
                        self.redo.clear();
                        self.undo.push(vec![ops::Undo::Moved { from: from.clone(), to: to.clone() }]);
                        self.pm().reload();
                        self.pm().select_name(value.trim());
                    }
                    Err(e) => self.toast(format!("{e}"), true),
                }
            }
            InputAction::Chmod(paths) => {
                // octal, or symbolic (u+x, g-w,o-rwx, a=r, +X), applied to each item's own mode
                if let Err(e) = fsx::parse_mode(value.trim(), 0o644, false) {
                    self.toast(e, true);
                    return Ok(());
                }
                use std::os::unix::fs::{MetadataExt, PermissionsExt};
                let mut errs = Vec::new();
                for p in &paths {
                    let res = std::fs::metadata(p).map_err(|e| e.to_string()).and_then(|m| {
                        let mode = fsx::parse_mode(value.trim(), m.mode(), m.is_dir())?;
                        std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).map_err(|e| e.to_string())
                    });
                    if let Err(e) = res {
                        errs.push(format!("{}: {e}", p.display()));
                    }
                }
                self.after_trash_op(paths.len() - errs.len(), errs, &format!("mode {}", value.trim()));
            }
            InputAction::Symlink { targets, dir, relative } => {
                let mut made = Vec::new();
                let mut errs = Vec::new();
                for t in &targets {
                    // one target: the name typed; several: each link named as its target
                    let name = if targets.len() == 1 && !value.trim().is_empty() {
                        value.trim().to_string()
                    } else {
                        t.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
                    };
                    let link = if Path::new(&name).is_absolute() { PathBuf::from(&name) } else { dir.join(&name) };
                    let pointee = if relative { relative_path(link.parent().unwrap_or(&dir), t) } else { t.clone() };
                    match std::os::unix::fs::symlink(&pointee, &link) {
                        Ok(()) => made.push(link),
                        Err(e) => errs.push(format!("{}: {e}", link.display())),
                    }
                }
                if !made.is_empty() {
                    self.redo.clear();
                    self.undo.push(made.iter().cloned().map(ops::Undo::Created).collect());
                }
                for p in &mut self.panels {
                    p.reload();
                }
                if errs.is_empty() {
                    self.toast(format!("{} link(s) made", made.len()), false);
                } else {
                    self.toast(errs.join("; "), true);
                }
            }
            InputAction::Chown(paths) => {
                if value.trim().is_empty() {
                    return Ok(());
                }
                let mut errs = Vec::new();
                for p in &paths {
                    if let Err(e) = fsx::chown(p, &value) {
                        errs.push(format!("{}: {e}", p.display()));
                    }
                }
                self.after_trash_op(paths.len() - errs.len(), errs, &format!("owner {}", value.trim()));
            }
            InputAction::Compress(dir, names) => {
                let out = self.resolve(&value);
                match crate::archive::compress_cmd(&dir, &names, &out) {
                    Ok(cmd) => self.start_command(JobKind::Compress, cmd, value.trim().to_string(), Some(out)),
                    Err(e) => self.toast(e, true),
                }
            }
            InputAction::CopyTo(src) => {
                let (dest, mask) = self.split_mask(&value);
                self.start_job_masked(JobKind::Copy, src, Some(dest), mask);
            }
            InputAction::PasteTo(src, cut) => {
                let (dest, mask) = self.split_mask(&value);
                if cut {
                    crate::config::save_buffer(&crate::config::Buffer::default());
                }
                self.start_job_masked(if cut { JobKind::Move } else { JobKind::Copy }, src, Some(dest), mask);
            }
            InputAction::MoveTo(src) => {
                let (dest, mask) = self.split_mask(&value);
                self.start_job_masked(JobKind::Move, src, Some(dest), mask);
            }
            InputAction::Mark(on) => {
                let n = self.pm().mark_glob(value.trim(), on);
                self.toast(format!("{} {n}", if on { "marked" } else { "unmarked" }), false);
            }
            InputAction::BookmarkAdd { remote, path } => {
                let name = value.trim().to_string();
                if name.is_empty() {
                    return Ok(());
                }
                let mut list = crate::config::load_bookmarks();
                list.retain(|b| b.name != name);
                list.push(crate::config::Bookmark { name: name.clone(), remote, path });
                match crate::config::save_bookmarks(&list) {
                    Ok(()) => self.toast(format!("bookmarked: {name} (bl lists them)"), false),
                    Err(e) => self.toast(e, true),
                }
            }
            InputAction::BookmarkRename { old } => {
                let name = value.trim().to_string();
                if name.is_empty() {
                    return Ok(());
                }
                let mut list = crate::config::load_bookmarks();
                list.retain(|b| b.name != name);
                if let Some(b) = list.iter_mut().find(|b| b.name == old) {
                    b.name = name;
                }
                if let Err(e) = crate::config::save_bookmarks(&list) {
                    self.toast(e, true);
                }
                self.bookmarks();
            }
            InputAction::TabName => {
                let name = value.trim();
                let at = self.tab;
                self.tab_names[at] = (!name.is_empty()).then(|| name.to_string());
            }
            InputAction::Goto => {
                let p = self.resolve(&value);
                if p.is_dir() {
                    self.pm().go(Place::Dir(p));
                } else {
                    self.toast(format!("not a directory: {}", p.display()), true);
                }
            }
            InputAction::Shell => {
                let cmd = value.trim();
                if cmd.is_empty() {
                    return Ok(());
                }
                if self.shell_history.last().map(String::as_str) != Some(cmd) {
                    self.shell_history.push(cmd.to_string());
                    crate::config::save_shell_history(&self.shell_history);
                }
                // in this panel's directory, typed into the one shell (its aliases, history, colours)
                let dir = self.p().dir().map(Path::to_path_buf).unwrap_or_else(fsx::home);
                if self.subshell.is_none() {
                    match crate::subshell::Subshell::start(&dir) {
                        Ok(s) => self.subshell = Some(s),
                        Err(e) => {
                            self.toast(format!("the shell did not start: {e}"), true);
                            return Ok(());
                        }
                    }
                }
                // a `cd` first only when the shell is somewhere else
                let line = if self.subshell.as_ref().and_then(|s| s.cwd()).as_deref() == Some(dir.as_path()) {
                    format!("{cmd}\n")
                } else {
                    let quoted = lvim_fuzzy_plugin::types::quote(&dir.to_string_lossy());
                    format!("cd -- {quoted} && {cmd}\n")
                };
                if let Some(sh) = &self.subshell
                    && let Err(e) = sh.send(&line)
                {
                    self.toast(format!("the shell: {e}"), true);
                    return Ok(());
                }
                return self.subshell(term);
            }
        }
        Ok(())
    }
}
