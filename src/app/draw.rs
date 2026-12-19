//! Drawing: the whole screen, a panel, the preview, the footer, the dialogs and the help.

use super::*;

impl App {
    pub(super) fn draw(&mut self, w: u16, h: u16) -> Canvas {
        self.term_rows = h as usize;
        self.term_cols = w;
        let l = self.look.clone();
        let mut cv = Canvas::new(w, h);
        cv.base_bg = l.panel.bg;
        cv.base_fg = l.panel.fg;
        cv.clear();
        if w < 30 || h < 8 {
            cv.put(0, 0, "lvc: the terminal is too small", l.panel, w);
            return cv;
        }
        // the lvim-fuzzy frame: a title bar, the content (inset by a blank ring), the button bar
        self.draw_title(&mut cv, &l, w);
        let area = Rect { x: 0, y: 1, w, h: h - 2 };
        let mid = ((w as u32 * self.split.clamp(15, 85) as u32 / 100) as u16).clamp(12, w.saturating_sub(12));
        self.split_x = mid;
        if self.viewer {
            // the file under the cursor on the whole screen (or the text git gave: a diff, a commit)
            let r = Rect { x: 1, y: area.y + 1, w: w.saturating_sub(2), h: area.h.saturating_sub(2) };
            self.list_rects = [Rect { x: 0, y: 0, w: 0, h: 0 }; 2];
            if self.view_text.is_some() {
                self.draw_text_view(&mut cv, &l, r);
            } else {
                self.draw_preview(&mut cv, &l, r);
            }
        } else if self.zoom {
            // the active panel alone, the whole width; the other one is not drawn
            let r = Rect { x: 1, y: area.y + 1, w: w.saturating_sub(2), h: area.h.saturating_sub(2) };
            self.list_rects[1 - self.active] = Rect { x: 0, y: 0, w: 0, h: 0 };
            self.draw_panel(&mut cv, &l, self.active, r);
        } else {
            // the separator between the two halves, as lfz draws it between its list and preview
            for y in area.y..area.y + area.h {
                cv.put(mid, y, "│", l.border, mid + 1);
            }
            let halves = [
                Rect { x: 1, y: area.y + 1, w: mid.saturating_sub(2), h: area.h.saturating_sub(2) },
                Rect { x: mid + 2, y: area.y + 1, w: w.saturating_sub(mid + 3), h: area.h.saturating_sub(2) },
            ];
            for (i, &r) in halves.iter().enumerate() {
                if self.quick && i != self.active {
                    self.list_rects[i] = Rect { x: 0, y: 0, w: 0, h: 0 };
                    self.draw_preview(&mut cv, &l, r);
                } else {
                    self.draw_panel(&mut cv, &l, i, r);
                }
            }
        }
        self.draw_footer(&mut cv, &l, h - 1, w);
        if self.help {
            self.draw_help(&mut cv, &l, w, h);
        }
        if self.dialog.is_some() {
            self.draw_dialog(&mut cv, &l, w, h);
        }
        if self.tip && self.dialog.is_none() && !self.help {
            self.draw_tip(&mut cv, &l, w, h);
        }
        // the notifications last: over everything, the popups too
        self.draw_toasts(&mut cv, &l, w, h);
        cv
    }

    /// The tooltip of Ctrl-i: the whole name of the row under the cursor (and where a link points), above the row, over the list.
    pub(super) fn draw_tip(&self, cv: &mut Canvas, l: &Look, _w: u16, _h: u16) {
        let p = &self.panels[self.active];
        let Some(e) = p.current() else { return };
        let list = self.list_rects[self.active];
        if list.w < 12 || list.h < 2 || p.cursor < p.offset || p.cursor - p.offset >= list.h as usize {
            return;
        }
        let mut text = e.name.clone();
        if let Some(t) = &e.target {
            text.push_str(" → ");
            text.push_str(t);
        }
        // the ribbon runs the whole width of the list; the icon and its space come first (3 cells), a cell of room at the end
        let inner = (list.w as usize).saturating_sub(self.name_x.get().max(3) as usize + 1).max(4);
        let mut lines: Vec<String> = Vec::new();
        let mut cur = String::new();
        for c in text.chars() {
            if str_width(&cur) + str_width(&c.to_string()) > inner {
                lines.push(std::mem::take(&mut cur));
            }
            cur.push(c);
        }
        if !cur.is_empty() {
            lines.push(cur);
        }
        let row_y = list.y + (p.cursor - p.offset) as u16;
        // above the row, or under it: where all the lines fit (above first); else the side with more room, cut to it
        let above = row_y - list.y;
        let below = (list.y + list.h).saturating_sub(row_y + 1);
        let want = lines.len() as u16;
        let up = if above >= want {
            true
        } else if below >= want {
            false
        } else {
            above >= below
        };
        let room = if up { above } else { below }.max(1);
        lines.truncate(room as usize);
        let bh = lines.len() as u16;
        let y = if up { row_y - bh } else { row_y + 1 };
        let st = Style { attrs: crossterm::style::Attributes::default(), ..l.input };
        let tx = list.x + self.name_x.get().max(3);
        for (k, line) in lines.iter().enumerate() {
            let yy = y + k as u16;
            cv.fill(Rect { x: list.x, y: yy, w: list.w, h: 1 }, st);
            // the icon where the rows' icons are, the text where their names start
            if k == 0 {
                let ix = list.x + 1;
                if let Some(id) = lvim_fuzzy_ui::iconimg::image_id(&e.name, e.is_dir()) {
                    cv.put_image_icon(ix, yy, id, st.bg, list.x + list.w);
                } else {
                    let (glyph, accent) = lvim_fuzzy_ui::lvim::icon(&e.name, e.is_dir());
                    cv.put(ix, yy, glyph, Style { fg: l.theme.color(accent).or(st.fg), ..st }, list.x + list.w);
                }
            }
            cv.put(tx, yy, line, st, list.x + list.w);
        }
    }

    /// The title bar: what the active panel is (upper case, as lfz titles its finder), and on the right
    /// its counter — or the running operation's progress.
    pub(super) fn draw_title(&self, cv: &mut Canvas, l: &Look, w: u16) {
        // on a remote the bar is red: this is another machine
        let bar = if self.p().remote().is_some() { red_bar(l) } else { l.title };
        cv.fill(Rect { x: 0, y: 0, w, h: 1 }, bar);
        let p = self.p();
        let what = if self.visual.is_some() {
            "VISUAL".to_string()
        } else if p.is_trash() {
            "TRASH".to_string()
        } else if p.remote().is_some() {
            if p.loading { "REMOTE …".to_string() } else { "REMOTE".to_string() }
        } else {
            "FILES".to_string()
        };
        let title = if p.query.is_empty() { format!(" {what} ") } else { format!(" {what}: {} ", p.query.to_uppercase()) };
        let right = match self.jobs.last() {
            Some(rj) => {
                let pct = if rj.total > 0 { rj.done * 100 / rj.total.max(1) } else { 0 };
                let spin = SPIN[(rj.started.elapsed().as_millis() / 120) as usize % SPIN.len()];
                let size = if matches!(rj.job.kind, JobKind::Copy | JobKind::Move) {
                    format!("{} / {}", fsx::human_size(rj.done), fsx::human_size(rj.total))
                } else {
                    format!("{} / {}", rj.done, rj.total)
                };
                let more = if self.jobs.len() > 1 { format!(" (+{} more · o t)", self.jobs.len() - 1) } else { String::new() };
                format!(" {spin} {} {pct}% · {size} · {}{more} · Esc cancels ", rj.job.kind.label(), rj.file)
            }
            None => {
                // the row the cursor is on (the `..` row is none), of the rows shown; with a filter, of all the entries too
                let all = p.entries.iter().filter(|e| !e.is_parent()).count();
                let pos = p.shown.iter().take(p.cursor.saturating_add(1)).filter(|&&ei| !p.entries[ei].is_parent()).count();
                let mut s = if p.query.is_empty() { format!(" {pos}/{all} ") } else { format!(" {pos}/{} ({all}) ", p.shown.len()) };
                if !p.marked.is_empty() {
                    s = format!("{}· {} marked, {} ", s, p.marked.len(), fsx::human_size(p.marked_size()));
                }
                s
            }
        };
        // the mode that has the screen is said at the right end of the bar, before the count, one at a time: the viewer (vf) over zoom (vz)
        // over the quick view (vv); leaving the viewer shows the one under it again
        let badge: Option<&str> = if self.viewer {
            Some(" VIEW ")
        } else if self.zoom {
            Some(" ZOOM ")
        } else if self.quick {
            Some(" PREVIEW ")
        } else {
            None
        };
        // the badge and the hairline before it
        let bw = badge.map_or(0, |b| str_width(b) as u16);
        let rw = str_width(&right) as u16;
        let mut x = cv.put(0, 0, &truncate(&title, w.saturating_sub(rw + bw + 1) as usize), title_word(l, &bar), w);
        // the tabs, when there are several: number and the active panel's directory, the current one lit
        let mut btns = self.tab_btns.borrow_mut();
        btns.clear();
        if self.tabs.len() > 1 {
            let lim = w.saturating_sub(rw + bw + 1);
            for i in 0..self.tabs.len() {
                let (panels, active) = match &self.tabs[i] {
                    Some(t) => (&t.panels, t.active),
                    None => (&self.panels, self.active),
                };
                let name = match (&self.tab_names[i], panels[active].dir()) {
                    (Some(own), _) => own.clone(),
                    (None, Some(d)) => d.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "/".into()),
                    (None, None) => "trash".into(),
                };
                // (no space before the number: the hairline is its left cell, the same space as right of the name)
                let text = format!("{} {} ", i + 1, truncate(&name, 16));
                // on a remote the tabs that are not this one are red too (the bar is)
                let mut st = if i == self.tab {
                    l.footer_label
                } else if self.p().remote().is_some() {
                    red_chip(l)
                } else {
                    l.footer_key
                };
                // the chip the focus is on: lit like a chosen button of the bottom bar (the bar's hue turned over, full background), whatever
                // tab it is, so it is seen moving along the bar (the current tab keeps its yellow when the focus is not there)
                if self.tab_focus == Some(i) {
                    st = title_word(l, &bar);
                }
                // the gap between the chips: a hairline in the bar's own colour (red on a remote)
                x = hairline(cv, x, 0, bar.bg, &st, lim);
                let x0 = x;
                x = cv.put(x, 0, &text, st, lim);
                btns.push((x0, x, i));
            }
        }
        cv.put(w.saturating_sub(rw), 0, &right, if self.p().remote().is_some() { bar } else { l.counter }, w);
        if let Some(word) = badge {
            let mut a = l.footer_label.attrs;
            a.set(crossterm::style::Attribute::Bold);
            let st = Style { attrs: a, ..l.footer_label };
            let bx = w.saturating_sub(rw + bw);
            let bx = hairline(cv, bx, 0, bar.bg, &st, w);
            cv.put(bx, 0, word.trim_start(), st, w.saturating_sub(rw));
        }
    }

    /// The buttons of the bottom bar: (key, label, the key a press sends). The key groups and the single keys; after
    /// a group's letter, that group's keys.
    pub(super) fn footer_keys(&self) -> Vec<(String, String, char)> {
        let mut items: Vec<(String, String, char)> = Vec::new();
        // the viewer has its own buttons; what cannot be done with this file now is not offered
        if self.viewer && self.view_text.is_none() && self.viewer_media() {
            let playing = self.player.path().is_some() && self.player.path() == self.p().current_path().as_deref();
            if playing {
                for (k, lab) in self.player.keys().into_iter().filter(|(k, _)| *k != "Esc") {
                    let c = if k == "space" { ' ' } else { k.chars().next().unwrap_or(' ') };
                    items.push((k.to_string(), lab.to_string(), c));
                }
            } else {
                items.push(("p".into(), "play".into(), 'p'));
                if self.viewer_positions() > 1 {
                    items.push(("J".into(), "next frame".into(), 'J'));
                    items.push(("K".into(), "previous frame".into(), 'K'));
                }
            }
            items.push(("q".into(), "close".into(), 'q'));
            return items;
        }
        if self.viewer {
            let pages = self.viewer_positions();
            for (k, lab, c) in
                [("j", "line down", 'j'), ("k", "line up", 'k'), ("Space", "page down", ' '), ("b", "page up", 'b'), ("g", "top", 'g'), ("G", "end", 'G')]
            {
                items.push((k.into(), lab.into(), c));
            }
            if pages > 1 {
                items.push(("J".into(), "next page".into(), 'J'));
                items.push(("K".into(), "previous page".into(), 'K'));
            }
            // a diff on the screen: its hunks
            for (k, lab, c) in self.text_buttons() {
                items.push((k, lab, c));
            }
            items.push(("q".into(), "close".into(), 'q'));
            return items;
        }
        if self.player_mode && self.group.is_none() {
            for (k, lab) in self.player.keys() {
                let c = match k {
                    "space" => ' ',
                    "Esc" => 'q',
                    k => k.chars().next().unwrap_or(' '),
                };
                items.push((k.to_string(), lab.to_string(), c));
            }
            return items;
        }
        if let Some(g) = self.group {
            let sub = self.sub;
            // the buttons that make sense now; one command on two keys is one button (the first key)
            let mut seen: Vec<&What> = Vec::new();
            for b in self.keymap.items(g, sub) {
                if !self.btn_visible(b) || seen.contains(&&b.what) {
                    continue;
                }
                seen.push(&b.what);
                items.push((b.key.to_string(), b.label.clone(), b.key));
            }
            if sub.is_none() {
                for (k, title) in self.keymap.subs_of(g) {
                    if self.sub_visible(g, k) {
                        items.push((k.to_string(), title.to_string(), k));
                    }
                }
                if g == 't' {
                    items.push(("1-9".into(), "tab number".into(), '1'));
                }
            }
        } else {
            // the groups: where a button can be used
            for (g, title) in &self.keymap.groups {
                if self.group_visible(*g) {
                    items.push((g.to_string(), title.clone(), *g));
                }
            }
        }
        items
    }

    /// The bottom bar: the key groups as buttons. With the focus on it (Ctrl-j) the chosen one is lit, as the
    /// buttons of the lvim Lua plugins; the mouse presses them too.
    pub(super) fn draw_footer(&mut self, cv: &mut Canvas, l: &Look, y: u16, w: u16) {
        cv.fill(Rect { x: 0, y, w, h: 1 }, l.panel);
        self.footer_btns.clear();
        if !self.chord_hints {
            return;
        }
        let keys = self.footer_keys();
        if let Some(f) = self.footer_focus {
            self.footer_focus = Some(f.min(keys.len().saturating_sub(1)));
        }
        let lit_key = Style { fg: l.footer_key.bg, bg: l.footer_key.fg, attrs: l.footer_key.attrs, ..l.footer_key };
        let lit_label = Style { fg: l.sel[0].fg, bg: l.sel[0].bg, attrs: l.sel[0].attrs, ..l.footer_label };
        let widths: Vec<usize> = keys.iter().map(|(k, lab, _)| str_width(k) + str_width(lab) + 4).collect();
        // (the hairline between two buttons is the left cell of the next one's key: the same space left of the key as right of it)
        let total: usize = widths.iter().sum::<usize>();
        self.footer_y = y;
        if (total as u16) < w {
            // it all fits: centred
            self.footer_off = 0;
            let mut x = (w - total as u16) / 2;
            for (i, (k, lab, n)) in keys.iter().enumerate() {
                let lit = self.footer_focus == Some(i);
                if i > 0 {
                    x = hairline(cv, x, y, l.panel.bg, if lit { &lit_key } else { &l.footer_key }, w);
                }
                let x0 = x;
                let ktxt = if i > 0 { format!("{k} ") } else { format!(" {k} ") };
                x = cv.put(x, y, &ktxt, if lit { lit_key } else { l.footer_key }, w);
                x = cv.put(x, y, &format!(" {lab} "), if lit { lit_label } else { l.footer_label }, w);
                self.footer_btns.push((x0, x, *n));
            }
            return;
        }
        // longer than the screen: it scrolls (← → in a group, the wheel, a click on the arrows, Ctrl-j and h / l);
        // the arrows ‹ › show that more is there
        let room = w.saturating_sub(4) as usize;
        let fits = |from: usize, to: usize| widths[from..=to].iter().sum::<usize>() <= room;
        if let Some(f) = self.footer_focus {
            self.footer_off = self.footer_off.min(f);
            while !fits(self.footer_off, f) && self.footer_off < f {
                self.footer_off += 1;
            }
        }
        self.footer_off = self.footer_off.min(keys.len() - 1);
        // never scroll past the point where the last button is in view
        while self.footer_off > 0 && fits(self.footer_off - 1, keys.len() - 1) {
            self.footer_off -= 1;
        }
        let mut x = 2u16;
        let mut last = self.footer_off;
        for i in self.footer_off..keys.len() {
            if !fits(self.footer_off, i) {
                break;
            }
            last = i;
        }
        if self.footer_off > 0 {
            cv.put(0, y, "‹ ", l.chevron, w);
            self.footer_btns.push((0, 2, '\u{2039}'));
        }
        #[allow(clippy::needless_range_loop)]
        for i in self.footer_off..=last {
            let (k, lab, n) = &keys[i];
            let lit = self.footer_focus == Some(i);
            if i > self.footer_off {
                x = hairline(cv, x, y, l.panel.bg, if lit { &lit_key } else { &l.footer_key }, w);
            }
            let x0 = x;
            let ktxt = if i > self.footer_off { format!("{k} ") } else { format!(" {k} ") };
            x = cv.put(x, y, &ktxt, if lit { lit_key } else { l.footer_key }, w);
            x = cv.put(x, y, &format!(" {lab} "), if lit { lit_label } else { l.footer_label }, w);
            self.footer_btns.push((x0, x, *n));
        }
        if last + 1 < keys.len() {
            cv.put(w.saturating_sub(2), y, " ›", l.chevron, w);
            self.footer_btns.push((w.saturating_sub(2), w, '\u{203a}'));
        }
    }

    /// Scroll the bar by `d` buttons.
    pub(super) fn footer_scroll(&mut self, d: isize) {
        let n = self.footer_keys().len();
        self.footer_off = (self.footer_off as isize + d).clamp(0, n.saturating_sub(1) as isize) as usize;
    }

    /// The tab bar has the focus (Ctrl-k): h / l (← →, Tab) choose a tab, Enter goes to it, Esc / j / ↓ / Ctrl-j back to the panels,
    /// Ctrl-k again out of lvc (Zellij).
    pub(super) fn tab_key(&mut self, k: KeyEvent) -> std::io::Result<()> {
        let n = self.tabs.len().max(1);
        let Some(f) = self.tab_focus else { return Ok(()) };
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match k.code {
            KeyCode::Char('l') | KeyCode::Right | KeyCode::Tab if !ctrl => self.tab_focus = Some((f + 1) % n),
            KeyCode::Char('h') | KeyCode::Left | KeyCode::BackTab if !ctrl => self.tab_focus = Some((f + n - 1) % n),
            KeyCode::Home | KeyCode::Char('0') | KeyCode::Char('^') => self.tab_focus = Some(0),
            KeyCode::End | KeyCode::Char('$') => self.tab_focus = Some(n - 1),
            KeyCode::Enter | KeyCode::Char(' ') => {
                self.tab_focus = None;
                self.go_tab(f);
            }
            KeyCode::Esc | KeyCode::Char('j') | KeyCode::Down => self.tab_focus = None,
            KeyCode::Char('k') if ctrl => {
                self.tab_focus = None;
                leave("up");
            }
            _ => {}
        }
        Ok(())
    }

    /// Ctrl-j on the bar: h / l (← →, Tab) choose, Enter / Space press, Esc / Ctrl-k / k back to the list.
    pub(super) fn footer_key(&mut self, k: KeyEvent, term: &mut Term) -> std::io::Result<()> {
        let n = self.footer_keys().len();
        let Some(f) = self.footer_focus else {
            return Ok(());
        };
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match k.code {
            KeyCode::Char('l') | KeyCode::Right | KeyCode::Tab if !ctrl => self.footer_focus = Some((f + 1) % n.max(1)),
            KeyCode::Char('h') | KeyCode::Left | KeyCode::BackTab if !ctrl => self.footer_focus = Some((f + n.max(1) - 1) % n.max(1)),
            KeyCode::Char('0') | KeyCode::Char('^') | KeyCode::Home => self.footer_focus = Some(0),
            KeyCode::Char('$') | KeyCode::End => self.footer_focus = Some(n.saturating_sub(1)),
            KeyCode::Enter | KeyCode::Char(' ') => {
                self.footer_focus = None;
                if let Some(&(_, _, num)) = self.footer_keys().get(f) {
                    let code = if num == '\u{1b}' { KeyCode::Esc } else { KeyCode::Char(num) };
                    self.key(KeyEvent::new(code, KeyModifiers::NONE), term)?;
                    // a button that opened a group of buttons: the focus stays on the bar (on the first of the new ones) — it was pressed,
                    // not typed; a command that ran leaves the bar
                    if self.group.is_some() {
                        self.footer_focus = Some(0);
                    }
                }
            }
            // Esc: a group that was opened closes first (the focus stays on the bar), then the bar is left; k / ↑ leave at once
            KeyCode::Esc if self.group.is_some() => {
                // a sub-group goes up to its group, a group closes
                if self.sub.take().is_none() {
                    self.group = None;
                }
                self.footer_off = 0;
                self.footer_focus = Some(0);
            }
            KeyCode::Esc | KeyCode::Char('k') | KeyCode::Up => {
                self.group = None;
                self.footer_focus = None;
            }
            // Ctrl-j again, on the bar already: out of lvc, down
            KeyCode::Char('j') if ctrl => leave("down"),
            // an F-key itself still works
            KeyCode::F(_) => {
                self.footer_focus = None;
                self.key(k, term)?;
            }
            _ => {}
        }
        Ok(())
    }

    /// The bar over a panel: the directory, drawn as lfz draws the file over its preview (icon, name,
    /// the parent dimmer).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_path_bar(
        &self,
        cv: &mut Canvas,
        l: &Look,
        r: Rect,
        path: &Path,
        shown: Option<&Path>,
        icon_override: Option<&str>,
        reserve: u16,
        active: bool,
    ) {
        let (f_bar, f_name, f_dir) = bar_styles(l, active);
        cv.fill(Rect { x: r.x, y: r.y, w: r.w, h: 1 }, f_bar);
        let limit = (r.x + r.w).saturating_sub(reserve);
        // the name shown: an archive's inside reads as `archive.zip/inner/dir`
        let label = shown.unwrap_or(path);
        let name = label.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| label.display().to_string());
        let image = match icon_override {
            Some(_) => None,
            None => lvim_fuzzy_ui::iconimg::image_id(&path.to_string_lossy(), path.is_dir()),
        };
        let mut x = if let Some(id) = image {
            let x = cv.put(r.x, r.y, " ", f_name, limit);
            cv.put_image_icon(x, r.y, id, f_name.bg, limit)
        } else {
            let (ic, accent) = match icon_override {
                Some(i) => (i, "blue"),
                None => lvim_fuzzy_ui::lvim::icon(&path.to_string_lossy(), path.is_dir()),
            };
            let icon_st = Style { fg: l.theme.color(accent).or(l.file_icon.fg), bg: f_name.bg.or(l.file_icon.bg), ..l.file_icon };
            cv.put(r.x, r.y, &format!(" {ic}"), icon_st, limit)
        };
        x = cv.put(x, r.y, &format!(" {name} "), f_name, limit);
        if let Some(parent) = label.parent().filter(|_| label.file_name().is_some()) {
            let d = fsx::tilde(parent);
            let d = if d.ends_with('/') { d } else { format!("{d}/") };
            cv.put(x, r.y, &format!(" {d} "), f_dir, limit);
        }
    }

    /// The notifications as the Neovim set (lvim-hud) draws them: one panel per level, at the right above the button bar. A panel has a header bar
    /// across its width — the level's glyph and name (plural when several) in the level's colour on a strong tint of it — and under it a body in a
    /// light tint with each notification: its title in bold (when it has one) and its text in the level's colour, a cell of padding at both sides.
    pub(super) fn draw_toasts(&self, cv: &mut Canvas, l: &Look, w: u16, h: u16) {
        use crossterm::style::Color;
        let blend = |a: Option<Color>, b: Option<Color>, t: f32| match (a, b) {
            (Some(Color::Rgb { r: r1, g: g1, b: b1 }), Some(Color::Rgb { r: r2, g: g2, b: b2 })) => {
                let m = |x: u8, y: u8| (x as f32 * (1.0 - t) + y as f32 * t) as u8;
                Some(Color::Rgb { r: m(r1, r2), g: m(g1, g2), b: m(b1, b2) })
            }
            (a, _) => a,
        };
        let bold = crossterm::style::Attributes::from(Attribute::Bold);
        let mut bottom = h.saturating_sub(3);
        // the panels: the worst level lowest (nearest the eye), the others above it
        for level in (0..LEVELS.len() as u8).rev() {
            let group: Vec<&Toast> = self.toasts.iter().filter(|t| t.level == level).collect();
            if group.is_empty() {
                continue;
            }
            let (name, _, glyph, colour) = LEVELS[level as usize];
            let accent = tint(l, colour, l.popup, l.popup.bg).fg;
            let (head_bg, title_bg, body_bg) = (blend(l.popup.bg, accent, 0.30), blend(l.popup.bg, accent, 0.20), blend(l.popup.bg, accent, 0.10));
            let max_w = (w as usize).saturating_sub(4).clamp(30, 100);
            let widest = group.iter().map(|t| t.text.lines().map(str_width).max().unwrap_or(0).max(str_width(&t.title))).max().unwrap_or(0);
            let pw = (widest + 4).clamp(40.min(max_w), max_w) as u16;
            // the rows: a title row (when it has a title) and up to three rows of text per notification
            let mut rows: Vec<(bool, String)> = Vec::new();
            for t in group.iter().rev().take(3).rev() {
                if !t.title.is_empty() {
                    rows.push((true, t.title.clone()));
                }
                for ln in t.text.lines().flat_map(|ln| pluginapi::wrap_line(ln, pw as usize - 2)).take(3) {
                    rows.push((false, ln));
                }
            }
            let ph = rows.len() as u16 + 1;
            if bottom < ph + 1 {
                break;
            }
            let (x, y) = (w - pw - 1, bottom - ph);
            let lim = x + pw;
            // the header bar
            let hstyle = Style { fg: accent, bg: head_bg, attrs: bold, ..l.popup };
            cv.fill(Rect { x, y, w: pw, h: 1 }, hstyle);
            let label = format!(" {glyph} {}{}", name[..1].to_uppercase() + &name[1..], if group.len() > 1 { "s" } else { "" });
            cv.put(x, y, &label, hstyle, lim);
            for (i, (is_title, text)) in rows.iter().enumerate() {
                let ry = y + 1 + i as u16;
                let st = if *is_title { Style { fg: accent, bg: title_bg, attrs: bold, ..l.popup } } else { Style { fg: accent, bg: body_bg, ..l.popup } };
                cv.fill(Rect { x, y: ry, w: pw, h: 1 }, st);
                cv.put(x + 1, ry, text, st, lim);
            }
            bottom = y.saturating_sub(1);
        }
    }

    /// One panel: its path bar, its query row (the lfz prompt), the rows, and the line about the entry
    /// under the cursor.
    pub(super) fn draw_panel(&mut self, cv: &mut Canvas, l: &Look, i: usize, r: Rect) {
        if r.h < 4 || r.w < 10 {
            return;
        }
        let active = i == self.active;
        // the path bar: brighter on the panel you are in
        let (f_bar, f_name, f_dir) = bar_styles(l, active);
        match self.panels[i].place.clone() {
            Place::Dir(d) => {
                let p = &self.panels[i];
                let fw = 2 + p.sort.label().len() as u16 + if p.reverse { 2 } else { 0 } + if p.hidden { 9 } else { 0 };
                // the branch and the counts of the git work tree the directory is in, left of the order flags
                let segs = plugin_bar(l, p, &f_dir);
                let gw: u16 = segs.iter().map(|(t, _)| str_width(t) as u16).sum();
                let gw = if r.w > fw + gw + 24 { gw } else { 0 };
                {
                    let shown = p.archive.as_ref().and_then(|a| d.strip_prefix(&a.root).ok().map(|rel| a.archive.join(rel)));
                    self.draw_path_bar(cv, l, r, &d, shown.as_deref(), None, fw + 1 + gw, active)
                }
                if gw > 0 {
                    let mut gx = r.x + r.w - fw - gw;
                    for (t, st) in &segs {
                        gx = cv.put(gx, r.y, t, *st, r.x + r.w);
                    }
                }
            }
            Place::Remote { remote, path } => {
                cv.fill(Rect { x: r.x, y: r.y, w: r.w, h: 1 }, f_bar);
                // an icon before the name, as the plugin says (`kind` of the place): a cloud, or a server (an image when the images are on)
                let cloud = self.place_info.get(remote.as_str()).and_then(|i| i["kind"].as_str()) == Some("cloud");
                let (img, glyph, accent) = if cloud { ("cloud-functions", "\u{f0c2}", "cyan") } else { ("server", "\u{f233}", "blue") };
                let lim = r.x + r.w;
                let x = match lvim_fuzzy_ui::iconimg::image_id(img, true) {
                    Some(id) => {
                        let x = cv.put(r.x, r.y, " ", f_name, lim);
                        cv.put_image_icon(x, r.y, id, f_name.bg, lim)
                    }
                    None => {
                        let st = Style { fg: l.theme.color(accent).or(l.file_icon.fg), bg: f_name.bg.or(l.file_icon.bg), ..l.file_icon };
                        cv.put(r.x, r.y, &format!(" {glyph}"), st, lim)
                    }
                };
                let x = cv.put(x, r.y, &format!(" {remote} "), tint(l, "yellow", f_name, f_name.bg), lim);
                let shown = if path.is_empty() { "/" } else { path.as_str() };
                cv.put(x, r.y, &format!(" {shown} "), f_dir, r.x + r.w);
            }
            Place::Trash => {
                cv.fill(Rect { x: r.x, y: r.y, w: r.w, h: 1 }, f_bar);
                // the trash folder's icon, as an image like the directories' (the font glyph when images are off)
                let x = match lvim_fuzzy_ui::iconimg::image_id("trash", true) {
                    Some(id) => {
                        let x = cv.put(r.x, r.y, " ", f_name, r.x + r.w);
                        cv.put_image_icon(x, r.y, id, f_name.bg, r.x + r.w)
                    }
                    None => {
                        let st = Style { fg: l.theme.color("red").or(l.file_icon.fg), ..l.file_icon };
                        cv.put(r.x, r.y, " 󰩹", st, r.x + r.w)
                    }
                };
                cv.put(x, r.y, " Trash ", f_name, r.x + r.w);
            }
        }
        // the order and the hidden-files flag, at the right end of the bar
        {
            let p = &self.panels[i];
            let flags = format!(" {}{}{} ", p.sort.label(), if p.reverse { " ↑" } else { "" }, if p.hidden { " · hidden" } else { "" });
            let fw = str_width(&flags) as u16;
            if r.w > fw + 20 {
                cv.put(r.x + r.w - fw, r.y, &flags, f_dir, r.x + r.w);
            }
        }
        // the prompt: the badge (bright on the active panel), then the field
        let py = r.y + 1;
        let p = &self.panels[i];
        let searching = active && self.searching;
        let badge_st = lvim_fuzzy_ui::lvim::search_badge_style(l);
        let input_st = lvim_fuzzy_ui::lvim::search_field(l);
        let x = cv.put_search_badge(r.x, py, badge_st, r.x + r.w);
        // the field starts right at the badge; what is typed starts where the names of the rows below do (their marker cell,
        // their icon, a space), so the two columns line up
        let field = Rect { x, y: py, w: (r.x + r.w).saturating_sub(x), h: 1 };
        cv.fill(field, input_st);
        let name_off = match self.name_x.get() {
            0 => 4,
            n => n,
        };
        let tx = field.x.max(r.x + name_off);
        let qx = if p.query.is_empty() {
            let ghost = if searching {
                ""
            } else if active {
                "C-f or / to filter"
            } else {
                ""
            };
            if searching {
                tx
            } else {
                cv.put(tx, py, ghost, Style { fg: l.prompt.fg, bg: input_st.bg, ..l.count }, field.x + field.w);
                0
            }
        } else {
            cv.put(tx, py, &p.query, input_st, field.x + field.w)
        };
        if searching && qx > 0 {
            // the caret: a thin bar (the left eighth of the cell) in the text's colour, not a block; where the query is empty the
            // hint is not drawn (it would start under the bar)
            let bar = Style { fg: input_st.fg, bg: input_st.bg, ..input_st };
            cv.put(qx, py, "\u{258F}", bar, field.x + field.w);
        }
        // the rows, between the prompt and the info line
        let list = Rect { x: r.x, y: r.y + 2, w: r.w, h: r.h.saturating_sub(3) };
        self.list_rects[i] = list;
        let pseudo = self.pseudo_view;
        let p = &mut self.panels[i];
        if pseudo {
            // the quick view of a folder: it scrolls by its own offset, its prompt row tells which rows show
            p.offset = p.offset.min(p.shown.len().saturating_sub(list.h as usize));
            let (off, total) = (p.offset, p.shown.len());
            lvim_fuzzy_ui::listview::scroll_bar(cv, l, Rect { x: r.x, y: py, w: r.w, h: 1 }, off, total, list.h as usize);
        }
        let p = &mut self.panels[i];
        if !pseudo {
            p.scroll(list.h as usize);
        }
        if let Some(e) = &p.error {
            cv.put(list.x + 1, list.y, &truncate(e, list.w as usize - 1), l.marker, list.x + list.w);
        } else if pseudo {
            // (the bar says `No data` for an empty folder)
        } else if p.shown.is_empty() {
            let msg = if p.query.is_empty() { "[empty]" } else { "[no matches]" };
            cv.put(list.x + 1, list.y, msg, l.count, list.x + list.w);
        }
        let role =
            |name: &str, fallback: &str| -> Style { l.theme.roles.get(name).copied().unwrap_or(Style { fg: l.theme.color(fallback), ..Style::default() }) };
        let (dir_st, exec_st, link_st, broken_st) = (role("dir", "blue"), role("exec", "green"), role("link", "cyan"), role("broken", "red"));
        // the size column's text: a file's size, a directory's count of entries
        let counts = &self.dir_counts;
        let size_of = |p: &Panel, e: &fsx::Entry| -> (String, &'static str) {
            if e.is_dir() {
                let path = p.dir().map(|d| d.join(&e.name));
                match path.and_then(|d| dir_count(counts, &d, e.mtime)) {
                    Some(n) => (format!("({n})"), look::DIR_SIZE),
                    None => ("(?)".to_string(), look::DIM),
                }
            } else {
                let h = fsx::human_size(e.size);
                let colour = lvim_fuzzy_ui::listview::size_colour(&h);
                (h, colour)
            }
        };
        // each column as wide as its widest value on screen: no padding past the longest name or size
        let (mut owner_w, mut group_w, mut size_w) = (0usize, 0usize, 0usize);
        for row in 0..list.h as usize {
            let Some(&ei) = p.shown.get(p.offset + row) else { break };
            let e = &p.entries[ei];
            if e.is_parent() {
                continue;
            }
            if self.cols.get("owner") {
                owner_w = owner_w.max(str_width(&fsx::user_name(e.uid)).min(16));
            }
            if self.cols.get("group") {
                group_w = group_w.max(str_width(&fsx::group_name(e.gid)).min(16));
            }
            if self.cols.get("size") {
                size_w = size_w.max(str_width(&size_of(p, e).0));
            }
        }
        // the columns in their order, and how wide each column a plugin brings is (the widest of what it answered)
        let col_order: Vec<(String, bool)> = self.cols.list.clone();
        let drop_order: Vec<String> = self.cols.importance().into_iter().rev().collect();
        let bookmarks = &self.bookmark_set;
        let plugin_col_w: std::collections::HashMap<&str, usize> = p
            .plugin_cells
            .iter()
            .map(|(k, (_, m))| (k.as_str(), m.values().map(|segs| segs.iter().map(|(t, _)| str_width(t)).sum::<usize>()).max().unwrap_or(0)))
            .collect();
        for row in 0..list.h as usize {
            let idx = p.offset + row;
            let Some(&ei) = p.shown.get(idx) else { break };
            let e = &p.entries[ei];
            let y = list.y + row as u16;
            let stripe = idx % 2;
            let is_cur = idx == p.cursor;
            let base = if is_cur && active {
                l.sel[stripe]
            } else if is_cur {
                Style { bg: l.cursor_line.bg.or(l.rows[stripe].bg), ..l.rows[stripe] }
            } else {
                l.rows[stripe]
            };
            cv.fill(Rect { x: list.x, y, w: list.w, h: 1 }, base);
            let lim = list.x + list.w;
            let marked = p.marked.contains(&e.name);
            let mut x = cv.put(list.x, y, if marked { "➤" } else { " " }, Style { bg: base.bg, ..l.marker }, lim);
            // the columns right of the name (Ctrl-c v), each in its own colour; the narrowest panel drops
            // them from the least needed (group, owner, permissions, type, date, size) so the name keeps room
            let mut cells: Vec<Cell> = Vec::new();
            if !e.is_parent() {
                let tb = base.bg;
                // in the order the columns are in (`vc`: J / K move one), each in its own colour
                for (id, on) in &col_order {
                    if !*on {
                        continue;
                    }
                    match id.as_str() {
                        "kind" if !p.is_trash() => {
                            let (_, t, colour) = look::kind_of(e);
                            // a folder that is bookmarked has a star where the cell's padding is
                            let kept = e.is_dir() && {
                                let key = match (p.dir(), p.remote()) {
                                    (Some(d), _) => Some((None, norm_path(&d.join(&e.name).to_string_lossy()))),
                                    (None, Some((r, path))) => Some((Some(r.to_string()), norm_path(&crate::panel::remote_join(path, &e.name)))),
                                    _ => None,
                                };
                                key.is_some_and(|k| bookmarks.contains(&k))
                            };
                            let st = tint(l, colour, base, tb);
                            if kept {
                                cells.push(Cell::segs("kind", vec![(format!("{t:<3}"), st), ("★".to_string(), tint(l, "yellow", base, tb))]));
                            } else {
                                cells.push(Cell::text("kind", format!("{t:<4}"), st));
                            }
                        }
                        "mode" if !p.is_trash() => cells.push(Cell::text("mode", fsx::mode_string(e), base)),
                        "owner" if !p.is_trash() => {
                            let u = fsx::user_name(e.uid);
                            let st = tint(l, look::owner_colour(e.uid), base, tb);
                            cells.push(Cell::text("owner", format!("{:<owner_w$}", truncate(&u, 16)), st));
                        }
                        "group" if !p.is_trash() => {
                            cells.push(Cell::text("group", format!("{:<group_w$}", truncate(&fsx::group_name(e.gid), 16)), tint(l, look::GROUP, base, tb)));
                        }
                        "size" => {
                            // a directory: how many entries it holds, in parentheses (a size it has not)
                            let (txt, colour) = size_of(p, e);
                            cells.push(Cell::text("size", format!("{txt:>size_w$}"), tint(l, colour, base, tb)));
                        }
                        "date" => {
                            let (txt, t) = if p.is_trash() {
                                let it = p.trash_items.get(ei);
                                (it.map(|t| t.deleted.replace('T', " ").chars().take(16).collect()).unwrap_or_default(), e.mtime)
                            } else {
                                (fsx::date_string(e.mtime), e.mtime)
                            };
                            cells.push(Cell::text("date", txt, tint(l, lvim_fuzzy_ui::listview::age_colour(t), base, tb)));
                        }
                        // a column a plugin brings: what it answered for this folder (nothing yet: no cell)
                        other if other.contains('.') => {
                            if let Some(segs) = p.plugin_cells.get(other).filter(|(d, _)| p.place_key().as_ref() == Some(d)).and_then(|(_, m)| m.get(&e.name)) {
                                let w = plugin_col_w.get(other).copied().unwrap_or(0);
                                let mut v: Vec<(String, Style)> = segs.iter().map(|(t, c)| (t.clone(), tint(l, c, base, tb))).collect();
                                let used: usize = v.iter().map(|(t, _)| str_width(t)).sum();
                                if used < w {
                                    v.push((" ".repeat(w - used), base));
                                }
                                cells.push(Cell::segs(&format!("x:{other}"), v));
                            }
                        }
                        _ => {}
                    }
                }
            }
            let width = |cells: &[Cell]| -> u16 { cells.iter().map(|c| c.width() + 2).sum::<u16>() + if cells.is_empty() { 0 } else { 1 } };
            // the narrowest panel drops them from the least needed so the name keeps room: the plugins' columns first, then group,
            // owner, permissions, type, date, size; the git letters stay
            // (`vc`, [ / ]: the least important goes first; a plugin's cell is keyed `x:<id>`)
            for drop in &drop_order {
                if lim.saturating_sub(x) >= width(&cells) + 14 {
                    break;
                }
                cells.retain(|c| c.key.strip_prefix("x:").unwrap_or(&c.key) != drop);
            }
            let rw = width(&cells);
            let name_lim = lim.saturating_sub(rw).max(x);
            // the icon: a Material image (iconimg) where the terminal takes them, else the Nerd glyph
            if let Some(id) = lvim_fuzzy_ui::iconimg::image_id(&e.name, e.is_dir()) {
                x = cv.put_image_icon(x, y, id, base.bg, name_lim);
            } else {
                let (glyph, accent) = lvim_fuzzy_ui::lvim::icon(&e.name, e.is_dir());
                let ifg = l.theme.color(accent).or(base.fg);
                x = cv.put(x, y, glyph, Style { fg: ifg, bg: base.bg, ..base }, name_lim);
            }
            x = cv.put(x, y, " ", base, name_lim);
            self.name_x.set(x.saturating_sub(list.x));
            // the name in its file-listing role (dir / exec / link / broken), the matches marked
            let kind_st = if e.broken {
                Some(broken_st)
            } else if matches!(e.kind, Kind::Link | Kind::LinkDir) {
                Some(link_st)
            } else if e.is_dir() {
                Some(dir_st)
            } else if e.is_exec() {
                Some(exec_st)
            } else {
                None
            };
            let ns = match kind_st {
                Some(k) => Style { fg: k.fg.or(base.fg), bg: base.bg, attrs: k.attrs, ..base },
                None => base,
            };
            let hl = p.hl.get(idx).cloned().unwrap_or_default();
            let mut name = e.name.clone();
            if e.is_dir() && !e.is_parent() {
                name.push('/');
            }
            let name_x0 = x;
            for (ci, ch) in name.chars().enumerate() {
                if x >= name_lim {
                    break;
                }
                let st = if hl.contains(&ci) { Style { fg: l.matched.fg, bg: base.bg, attrs: l.matched.attrs, ..ns } } else { ns };
                let mut b = [0u8; 4];
                x = cv.put(x, y, ch.encode_utf8(&mut b), st, name_lim);
            }
            if matches!(e.kind, Kind::Link | Kind::LinkDir)
                && let Some(t) = &e.target
            {
                cv.put(x, y, &format!(" → {t}"), tint(l, "cyan", base, base.bg), name_lim);
            }
            // a name (and a link's target) that does not fit ends in an ellipsis: it is cut, Ctrl-i shows all of it
            {
                let full = str_width(&name)
                    + match (&e.kind, &e.target) {
                        (Kind::Link | Kind::LinkDir, Some(t)) => str_width(&format!(" → {t}")),
                        _ => 0,
                    };
                if name_lim > name_x0 && name_x0 as usize + full > name_lim as usize {
                    cv.put(name_lim - 1, y, "…", Style { fg: l.matched.fg, bg: base.bg, ..base }, name_lim);
                }
            }
            let mut cx = lim - rw;
            for c in &cells {
                cx = cv.put(cx, y, "  ", base, lim);
                cx = match &c.segs {
                    Some(segs) => segs.iter().fold(cx, |cx, (t, st)| cv.put(cx, y, t, *st, lim)),
                    None if c.key == "mode" => put_mode(cv, l, cx, y, &c.text, base, lim),
                    None => cv.put(cx, y, &c.text, c.st, lim),
                };
            }
            if !cells.is_empty() {
                cv.put(cx, y, " ", base, lim);
            }
        }
        // the scrollbar, in the blank column right of the rows (the ring), whenever there is more than shows (as lfz's)
        lvim_fuzzy_ui::listview::thumb(cv, list.x + list.w, list.y, list.h as usize, p.offset, p.shown.len(), Style { bg: l.panel.bg, ..l.scrollbar });
        // the line about the entry under the cursor (dim, as lfz's counters)
        let iy = r.y + r.h - 1;
        let info = match p.current() {
            Some(e) if p.is_trash() => {
                let it = p.current_trash_item();
                format!(" {}  deleted {}", fsx::human_size(e.size), it.map(|t| t.deleted.as_str()).unwrap_or(""))
            }
            Some(e) if !e.is_parent() => {
                let e = e.clone();
                put_facts(cv, l, r.x, iy, &e, l.count, r.x + r.w, true);
                return;
            }
            _ => String::new(),
        };
        cv.put(r.x, iy, &truncate(&info, r.w as usize), l.count, r.x + r.w);
    }

    /// The quick view: as lfz's preview — the file bar, then the body.
    pub(super) fn draw_preview(&mut self, cv: &mut Canvas, l: &Look, r: Rect) {
        if r.h >= 3
            && r.w >= 8
            && let Some((remote, rpath)) = self.remote_dir_under_cursor()
        {
            self.draw_remote_dir_view(cv, l, r, remote, rpath);
            return;
        }
        let path = self.pcur();
        let Some(path) = path.filter(|p| !p.as_os_str().is_empty()) else {
            // a remote file that could not be had: why, in the pane
            if let Some((remote, _)) = self.p().remote().map(|(a, b)| (a.to_string(), b.to_string()))
                && let Some(e) = self.p().current().cloned().filter(|e| !e.is_parent() && !e.is_dir())
                && let Some(rpath) = self.p().remote_path_of(&e)
                && let Some(why) = self.fetch_failed.get(&(remote.clone(), rpath.clone(), e.size, e.mtime))
                && r.h >= 3
            {
                cv.put(r.x + 1, r.y + 1, "no preview: the file could not be downloaded", l.marker, r.x + r.w);
                cv.put(r.x + 1, r.y + 2, &truncate(why, r.w.saturating_sub(2) as usize), l.panel, r.x + r.w);
            }
            return;
        };
        if r.h < 3 || r.w < 8 {
            return;
        }
        // a folder is shown as a panel is: the same rows, columns and colours, no cursor. Its path is remembered too, or `pv_follow`
        // takes every key for a move to another entry and puts the scroll back to the top
        if path.is_dir() && self.p().remote().is_none() {
            self.pv_path = Some(path.to_string_lossy().into_owned());
            self.draw_dir_view(cv, l, r, &path);
            return;
        }
        self.draw_path_bar(cv, l, r, &path, None, None, 0, false);
        let inner = Rect { x: r.x, y: r.y + 1, w: r.w, h: r.h - 1 };
        let ps = path.to_string_lossy().into_owned();
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| ps.clone());
        if self.pv_path.as_deref() != Some(ps.as_str()) {
            self.pv_path = Some(ps.clone());
            self.pv_off = 0;
        }
        // a device, a pipe, a socket is no file to read: a pipe would block, a device may never end (and one on a disk mounted `nodev` is refused)
        if let Some(what) = special_kind(&path) {
            self.drawer.forget();
            cv.put(inner.x + 1, inner.y, &format!("{what}: not read"), l.counter, inner.x + inner.w);
            return;
        }
        self.pv_inner = Some(inner);
        // the viewer on a sound or a video IS the player: open, paused on the first picture (Space plays)
        if self.viewer
            && self.view_text.is_none()
            && self.player.path() != Some(path.as_path())
            && matches!(lvim_fuzzy_ui::media::kind_of(&path), Some(lvim_fuzzy_ui::media::Kind::Audio | lvim_fuzzy_ui::media::Kind::Video))
        {
            // the preview's picture stays till the player's first one is here
            self.player.start(&path, inner, true);
        }
        // the player: a video in the preview's place, a sound under the preview; its state in the last row
        // till its first picture the preview stays as it was (the place is not blank while the player starts)
        if self.player.path() == Some(path.as_path()) && inner.h >= 2 && self.player.ready() {
            let above = Rect { h: inner.h - 1, ..inner };
            let row = Rect { y: inner.y + inner.h - 1, h: 1, ..inner };
            self.player.draw_status(cv, l, row);
            if self.player.has_picture() {
                self.drawer.forget();
                self.player.draw_picture(cv, l, above);
                return;
            }
            if let PluginShow::Drawn = self.draw_plugin_preview(cv, l, above, &path) {
                return;
            }
            self.drawer.forget();
            return;
        }
        let is_file = path.is_file();
        // the preview plugins first: they choose the engine from their configuration for this file's type
        let mut via_nvim = false;
        let shown = self.draw_plugin_preview(cv, l, inner, &path);
        if !matches!(shown, PluginShow::Drawn) {
            // a picture put on the terminal earlier is taken off when something else takes the place
            self.drawer.forget();
        }
        match shown {
            PluginShow::Drawn => return,
            PluginShow::Builtin => {
                self.draw_file_preview(cv, l, inner, &ps);
                return;
            }
            PluginShow::Nvim => via_nvim = true,
            PluginShow::NotMine => {}
        }
        // a user previewer for this file (config [previewers] / a plugin): its output, ANSI colours kept
        if is_file
            && !via_nvim
            && let Some(pi) = self.previewers.iter().position(|p| p.applies(&name))
        {
            self.draw_previewer(cv, l, inner, pi, &path);
            return;
        }
        // a real Neovim for files (when configured and it starts); the built-in preview until it has
        // painted this file, and for directories
        if is_file && !self.nvim_failed {
            if self.nvim.is_none() {
                match Nvim::start(&self.cfg.nvim, None, self.cfg.pool, self.wake_tx.clone()) {
                    Ok(n) => self.nvim = Some(n),
                    Err(_) => self.nvim_failed = true,
                }
            }
            if let Some(n) = self.nvim.as_mut() {
                // the bar of the lines shown takes the first row, the text starts under the icons' column (one cell in), as the other previews
                n.size(inner.w.saturating_sub(1) as usize, inner.h.saturating_sub(1) as usize);
                let shown = n.grid.lock().unwrap().shown.clone();
                if shown.as_deref() != Some(ps.as_str()) {
                    let pending = self.pv_path_sent.as_deref() != Some(ps.as_str());
                    if pending {
                        n.open(&ps, 0, 0, "", "");
                        self.pv_path_sent = Some(ps.clone());
                    }
                } else {
                    let g = n.grid.lock().unwrap();
                    if g.exited {
                        drop(g);
                        self.nvim = None;
                        self.nvim_failed = true;
                    } else if g.ready {
                        let (top, bot, total) = g.view;
                        if total > 0 {
                            let shown = (bot + 1).saturating_sub(top.max(1));
                            lvim_fuzzy_ui::listview::scroll_bar(cv, l, Rect { h: 1, ..inner }, top.max(1) - 1, total, shown.max(1));
                            lvim_fuzzy_ui::listview::thumb_view(
                                cv,
                                inner.x + inner.w,
                                inner.y + 1,
                                inner.h.saturating_sub(1) as usize,
                                top.max(1) - 1,
                                shown.max(1),
                                total,
                                Style { bg: l.panel.bg, ..l.preview_scrollbar },
                            );
                        }
                        // the indent is padding, not margin: the cell left of the text is the preview's own colour, as the text rows are
                        if g.default_bg.is_some() {
                            for row in 0..inner.h.saturating_sub(1) {
                                cv.fill(Rect { x: inner.x, y: inner.y + 1 + row, w: 1, h: 1 }, Style { bg: g.default_bg, ..Style::default() });
                            }
                        }
                        let (gw, gh) = (g.w.min(inner.w.saturating_sub(1) as usize), g.h.min(inner.h.saturating_sub(1) as usize));
                        for row in 0..gh {
                            for col in 0..gw {
                                let cell = &g.cells[row * g.w + col];
                                if cell.as_str().is_empty() {
                                    continue;
                                }
                                let st = g.style(cell.hl);
                                let x = inner.x + 1 + col as u16;
                                let y = inner.y + 1 + row as u16;
                                cv.fill(Rect { x, y, w: 1, h: 1 }, Style { bg: st.bg, ..Style::default() });
                                cv.put(x, y, cell.as_str(), st, inner.x + inner.w);
                            }
                        }
                        return;
                    }
                }
            }
        }
        self.draw_file_preview(cv, l, inner, &ps);
    }

    /// The quick view of a folder: a panel made of it (without `..`, the order and the hidden flag of the panel you are in) drawn by `draw_panel`
    /// in the other panel's place, its prompt row being the bar of the lines shown.
    pub(super) fn draw_dir_view(&mut self, cv: &mut Canvas, l: &Look, r: Rect, path: &Path) {
        let (hidden, sort, reverse) = {
            let a = self.p();
            (a.hidden, a.sort, a.reverse)
        };
        let mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok();
        let key = format!("{}|{hidden}|{}|{reverse}|{mtime:?}", path.display(), sort.label());
        if self.pv_panel.as_ref().map(|(k, _)| k.as_str()) != Some(key.as_str()) {
            let mut p = Panel::new(path.to_path_buf(), hidden);
            p.sort = sort;
            p.reverse = reverse;
            p.reload();
            p.entries.retain(|e| !e.is_parent());
            p.refilter();
            p.cursor = usize::MAX;
            self.pv_panel = Some((key, p));
            self.pv_off = 0;
        }
        self.draw_pseudo_panel(cv, l, r);
    }

    /// Draw the panel of the quick view of a folder (`pv_panel`) in the other panel's place: its prompt row is the bar of the lines shown.
    pub(super) fn draw_pseudo_panel(&mut self, cv: &mut Canvas, l: &Look, r: Rect) {
        let other = 1 - self.active;
        let Some((key, mut pseudo)) = self.pv_panel.take() else { return };
        pseudo.offset = self.pv_off;
        std::mem::swap(&mut self.panels[other], &mut pseudo);
        self.pseudo_view = true;
        self.draw_panel(cv, l, other, r);
        self.pseudo_view = false;
        std::mem::swap(&mut self.panels[other], &mut pseudo);
        self.pv_off = pseudo.offset;
        self.pv_panel = Some((key, pseudo));
    }

    /// The remote folder under the cursor of a remote panel: (the remote, its path in it).
    pub(super) fn remote_dir_under_cursor(&self) -> Option<(String, String)> {
        let p = self.p();
        let (remote, _) = p.remote()?;
        let e = p.current().filter(|e| !e.is_parent() && e.is_dir())?;
        Some((remote.to_string(), p.remote_path_of(e)?))
    }

    /// The quick view of a remote folder: it is listed by the plugin (asked once, kept while the cursor stays), then drawn as a panel is.
    pub(super) fn draw_remote_dir_view(&mut self, cv: &mut Canvas, l: &Look, r: Rect, remote: String, rpath: String) {
        let (hidden, sort, reverse) = {
            let a = self.p();
            (a.hidden, a.sort, a.reverse)
        };
        let key = format!("remote:{remote}:{rpath}|{hidden}|{}|{reverse}", sort.label());
        if self.pv_panel.as_ref().map(|(k, _)| k.as_str()) != Some(key.as_str()) {
            let mut p = Panel::new(PathBuf::from("/"), hidden);
            p.sort = sort;
            p.reverse = reverse;
            p.place = Place::Remote { remote: remote.clone(), path: rpath.clone() };
            match self.remote_client().call("list", serde_json::json!({"remote": remote, "path": rpath})) {
                Ok(tag) => {
                    p.remote_tag = Some(tag);
                    self.remote_tasks.insert(tag, RemoteTask::List);
                }
                Err(e) => p.set_remote_error(e),
            }
            p.cursor = usize::MAX;
            self.pv_panel = Some((key, p));
            self.pv_off = 0;
        }
        if self.pv_panel.as_ref().is_some_and(|(_, p)| p.remote_tag.is_some()) {
            cv.put(r.x + 1, r.y, "…", l.counter, r.x + r.w);
            return;
        }
        self.draw_pseudo_panel(cv, l, r);
    }

    pub(super) fn draw_file_preview(&mut self, cv: &mut Canvas, l: &Look, inner: Rect, path: &str) {
        let Some(view) = self.loader.view(path) else {
            return;
        };
        if let Some(note) = &view.note {
            cv.put(inner.x + 1, inner.y, note, l.counter, inner.x + inner.w);
            return;
        }
        let total = view.lines.len();
        // the bar takes the first row; the text is under it, starting where the icons of the panels' rows do
        let h = (inner.h as usize).saturating_sub(1);
        self.pv_off = self.pv_off.min(total.saturating_sub(h));
        lvim_fuzzy_ui::listview::scroll_bar(cv, l, Rect { h: 1, ..inner }, self.pv_off, total, h);
        // the scrollbar stands in the blank column right of the text (the ring), as lfz's
        lvim_fuzzy_ui::listview::thumb(cv, inner.x + inner.w, inner.y + 1, h, self.pv_off, total, Style { bg: l.panel.bg, ..l.preview_scrollbar });
        let inner = Rect { x: inner.x + 1, y: inner.y + 1, w: inner.w.saturating_sub(1), h: inner.h.saturating_sub(1) };
        let wrap = self.cfg.preview_wrap;
        let right = inner.x + inner.w;
        let mut row = 0usize;
        for (i, line) in view.lines.iter().skip(self.pv_off).take(h).enumerate() {
            if row >= h {
                break;
            }
            let mut y = inner.y + row as u16;
            row += 1;
            let mut x = inner.x;
            let spans = view.spans.get(self.pv_off + i);
            for (ci, ch) in line.chars().enumerate() {
                let cw = lvim_fuzzy_ui::canvas::char_width(ch) as u16;
                if wrap && x + cw > right {
                    // the line goes on under itself
                    if row >= h {
                        break;
                    }
                    y = inner.y + row as u16;
                    row += 1;
                    x = inner.x;
                }
                if x >= right {
                    break;
                }
                let ch = if ch == '\t' { ' ' } else { ch };
                let mut st = l.panel;
                if let Some(sp) = spans
                    && let Some(&(_, _, tok)) = sp.iter().find(|s| s.0 as usize <= ci && ci < s.1 as usize)
                {
                    let (a, italic, bold) = lvim_fuzzy_ui::syntax::accent(tok);
                    st.fg = l.theme.color(a).or(st.fg);
                    if italic {
                        st.attrs.set(Attribute::Italic);
                    }
                    if bold {
                        st.attrs.set(Attribute::Bold);
                    }
                }
                let mut b = [0u8; 4];
                x = cv.put(x, y, ch.encode_utf8(&mut b), st, inner.x + inner.w);
            }
        }
    }

    pub(super) fn draw_previewer(&mut self, cv: &mut Canvas, l: &Look, inner: Rect, pi: usize, path: &Path) {
        let mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok();
        let key = format!("{}\0{}\0{:?}\0{}", self.previewers[pi].name, path.display(), mtime, inner.w);
        let have = self.pv_out.lock().unwrap().get(&key).cloned();
        let Some(lines) = have else {
            let map = self.pv_out.clone();
            let wake = self.wake_tx.clone();
            let pv = self.previewers[pi].clone();
            let ctx = crate::plugins::Ctx {
                file: Some(path.to_path_buf()),
                files: vec![path.to_path_buf()],
                dir: path.parent().map(Path::to_path_buf).unwrap_or_else(fsx::home),
                other: self.other().dir().map(Path::to_path_buf),
            };
            let cols = inner.w;
            map.lock().unwrap().insert(key.clone(), vec!["…".into()]);
            std::thread::spawn(move || {
                let mut cmd = crate::plugins::command(&pv.command, &ctx, pv.dir.as_deref());
                // the preview's size, as fzf gives its previewers
                cmd.env("LVC_PREVIEW_COLUMNS", cols.to_string()).env("FZF_PREVIEW_COLUMNS", cols.to_string()).stdin(std::process::Stdio::null());
                let lines = match cmd.output() {
                    Ok(o) => {
                        let mut v: Vec<String> = String::from_utf8_lossy(&o.stdout).lines().map(str::to_string).collect();
                        if v.is_empty() {
                            v = String::from_utf8_lossy(&o.stderr).lines().map(str::to_string).collect();
                        }
                        v
                    }
                    Err(e) => vec![format!("{}: {e}", pv.name)],
                };
                map.lock().unwrap().insert(key, lines);
                let _ = wake.send(());
            });
            return;
        };
        let h = (inner.h as usize).saturating_sub(1);
        self.pv_off = self.pv_off.min(lines.len().saturating_sub(h));
        lvim_fuzzy_ui::listview::scroll_bar(cv, l, Rect { h: 1, ..inner }, self.pv_off, lines.len(), h);
        lvim_fuzzy_ui::listview::thumb(cv, inner.x + inner.w, inner.y + 1, h, self.pv_off, lines.len(), Style { bg: l.panel.bg, ..l.preview_scrollbar });
        let inner = Rect { x: inner.x + 1, y: inner.y + 1, w: inner.w.saturating_sub(1), h: inner.h.saturating_sub(1) };
        let mut carry = Style::default();
        let wrap = self.cfg.preview_wrap;
        let right = inner.x + inner.w;
        let mut row = 0usize;
        for (i, line) in lines.iter().enumerate() {
            let (text, runs, end) = lvim_fuzzy_ui::ansi::parse(line, carry);
            carry = end;
            if i < self.pv_off {
                continue;
            }
            if row >= h {
                break;
            }
            let mut y = inner.y + row as u16;
            row += 1;
            let mut x = inner.x;
            for (bi, ch) in text.char_indices() {
                if ch.is_control() && ch != '\t' {
                    continue;
                }
                let cw = lvim_fuzzy_ui::canvas::char_width(ch) as u16;
                if wrap && x + cw > right {
                    if row >= h {
                        break;
                    }
                    y = inner.y + row as u16;
                    row += 1;
                    x = inner.x;
                }
                if x >= right {
                    break;
                }
                let st = lvim_fuzzy_ui::ansi::style_at(&runs, bi);
                let st = Style { fg: st.fg.or(l.panel.fg), bg: st.bg.or(l.panel.bg), ..st };
                let ch = if ch == '\t' { ' ' } else { ch };
                let mut b = [0u8; 4];
                x = cv.put(x, y, ch.encode_utf8(&mut b), st, right);
            }
        }
    }

    /// A popup as lfz draws them: a block in the popup colours, its frame of spaces in the border colour,
    /// the title on the frame.
    pub(super) fn popup(&self, cv: &mut Canvas, l: &Look, (w, h): (u16, u16), (pw, ph): (u16, u16), title: &str) -> Rect {
        let pw = pw.min(w.saturating_sub(4)).max(10);
        // one blank row between the title edge and the content, as the content ends with one before the
        // bottom edge (the hints row is followed by the frame): the same air above and below
        let ph = (ph + 1).min(h.saturating_sub(2)).max(4);
        let r = Rect { x: (w - pw) / 2, y: (h - ph) / 2, w: pw, h: ph };
        cv.fill(r, l.popup_border);
        cv.fill(Rect { x: r.x + 1, y: r.y + 1, w: r.w - 2, h: r.h - 2 }, l.popup);
        let t = format!(" {title} ");
        let tw = str_width(&t) as u16;
        cv.put(r.x + (r.w.saturating_sub(tw)) / 2, r.y, &t, l.title, r.x + r.w);
        Rect { x: r.x + 2, y: r.y + 2, w: r.w.saturating_sub(4), h: r.h.saturating_sub(3) }
    }

    pub(super) fn draw_dialog(&self, cv: &mut Canvas, l: &Look, w: u16, h: u16) {
        let Some(d) = &self.dialog else { return };
        let text = Style { bg: l.popup.bg, ..l.popup };
        match d {
            Dialog::Form { spec, vals, focus, open, .. } => {
                let vis = form_visible(spec, vals);
                let lw = vis.iter().map(|&i| str_width(&spec.fields[i].label) + 2).max().unwrap_or(8).max(8) as u16;
                let r = self.popup(cv, l, (w, h), (84, vis.len() as u16 + 7), &spec.title);
                let lim = r.x + r.w;
                let fx = r.x + lw + 2;
                let fw = lim.saturating_sub(fx);
                let label = Style { fg: l.theme.color("blue").or(text.fg), ..text };
                let rev_of = |st: Style| Style { attrs: crossterm::style::Attributes::from(Attribute::Reverse), ..st };
                for (n, &i) in vis.iter().enumerate() {
                    let f = &spec.fields[i];
                    let y = r.y + n as u16;
                    let marker = if !f.choice && !f.suggest.is_empty() { " ▾" } else { "" };
                    cv.put(r.x, y, &format!("{}{marker}", f.label), label, lim);
                    let st = if *focus == n { l.sel[0] } else { l.input };
                    cv.fill(Rect { x: fx, y, w: fw, h: 1 }, st);
                    let raw = vals.get(&f.id).map(String::as_str).unwrap_or("");
                    let (val, edit) = if f.choice {
                        (format!("{}   ‹ ›", f.options.iter().find(|(_, v)| v == raw).map_or("", |(l, _)| l.as_str())), false)
                    } else {
                        (raw.to_string(), !f.locked)
                    };
                    if val.is_empty() && !f.hint.is_empty() {
                        // the hint is the same colour whether the row is chosen or not; the cursor stands BEFORE it
                        if *focus == n && edit {
                            cv.put(fx + 1, y, " ", rev_of(st), lim);
                            cv.put(fx + 2, y, &f.hint, Style { bg: st.bg, ..l.count }, lim.saturating_sub(1));
                        } else {
                            cv.put(fx + 1, y, &f.hint, Style { bg: st.bg, ..l.count }, lim.saturating_sub(1));
                        }
                        continue;
                    }
                    let x = cv.put(fx + 1, y, &val, st, lim.saturating_sub(1));
                    if *focus == n && edit {
                        cv.put(x, y, " ", rev_of(st), lim);
                    }
                }
                let by = r.y + 1 + vis.len() as u16;
                let lit_key = Style { fg: l.footer_key.bg, bg: l.footer_key.fg, ..l.footer_key };
                let (ok_i, cancel_i) = (vis.len(), vis.len() + 1);
                let bx = r.x + (r.w.saturating_sub(20)) / 2;
                let x = cv.put(bx, by, "   OK   ", if *focus == ok_i { lit_key } else { l.footer_key }, lim);
                let x = cv.put(x, by, "  ", text, lim);
                cv.put(x, by, " Cancel ", if *focus == cancel_i { lit_key } else { l.footer_key }, lim);
                hints(cv, l, r.x, by + 1, lim, &[("Tab", "next"), ("Enter", "choose"), ("Esc", "cancel")]);
                if !spec.note.is_empty() {
                    cv.put(r.x, by + 2, &spec.note, Style { fg: l.theme.color("red").or(text.fg), bg: l.popup.bg, ..text }, lim);
                }
                // the open drop-down, over what is below its row
                if let Some(list) = open {
                    let m = list.matches();
                    let y0 = r.y + *focus as u16 + 1;
                    let rows = (m.len() as u16).clamp(1, 8);
                    let bx = Rect { x: fx, y: y0, w: fw, h: rows + 1 };
                    cv.fill(bx, l.popup_border);
                    let qline = if list.query.is_empty() { "type to filter".to_string() } else { format!("› {}", list.query) };
                    cv.put(fx + 1, y0, &qline, Style { bg: l.popup_border.bg, ..l.count }, lim);
                    let start = list.sel.saturating_sub(rows as usize - 1);
                    for (n, &i) in m.iter().enumerate().skip(start).take(rows as usize) {
                        let y = y0 + 1 + (n - start) as u16;
                        let st = if n == list.sel { l.sel[0] } else { l.rows[n % 2] };
                        cv.fill(Rect { x: fx, y, w: fw, h: 1 }, st);
                        cv.put(fx + 1, y, &list.items[i].0, st, lim.saturating_sub(1));
                    }
                    if m.is_empty() {
                        cv.put(fx + 1, y0 + 1, "(no match)", Style { bg: l.popup_border.bg, ..l.count }, lim);
                    }
                }
            }
            Dialog::Tasks { sel } => {
                let rows: Vec<String> = self
                    .jobs
                    .iter()
                    .map(|rj| {
                        let pct = if rj.total > 0 { rj.done * 100 / rj.total.max(1) } else { 0 };
                        let secs = rj.started.elapsed().as_secs();
                        format!("{:<9} {:>3}%  {:>5}s  {}", rj.job.kind.label(), pct, secs, rj.file)
                    })
                    .collect();
                let lw = rows.iter().map(|r| str_width(r)).max().unwrap_or(20).max(36) as u16;
                let r = self.popup(cv, l, (w, h), (lw + 4, rows.len() as u16 + 4), "Operations");
                let lim = r.x + r.w;
                for (i, row) in rows.iter().enumerate() {
                    let y = r.y + i as u16;
                    let st = if i == *sel { l.sel[0] } else { text };
                    cv.fill(Rect { x: r.x, y, w: r.w, h: 1 }, st);
                    cv.put(r.x + 1, y, row, st, lim);
                }
                hints(cv, l, r.x, r.y + rows.len() as u16 + 1, lim, &[("x", "cancel"), ("j/k", "move"), ("Esc", "close")]);
            }
            Dialog::Columns { sel } => {
                let all: Vec<(String, bool, String)> = self.cols.list.iter().map(|(k, on)| (k.clone(), *on, self.col_label(k))).collect();
                let lw = all.iter().map(|(_, _, lab)| str_width(lab)).max().unwrap_or(10) as u16;
                // the importance: 1 = the most important, the last one goes first when the width runs out
                let rank_order = self.cols.importance();
                let r = self.popup(cv, l, (w, h), ((lw + 22).max(84), all.len() as u16 + 4), "Columns");
                let lim = r.x + r.w;
                let on_st = Style { fg: l.theme.color("green").or(text.fg), ..text };
                let dim = Style { bg: l.popup.bg, ..l.count };
                for (i, (key, set, lab)) in all.iter().enumerate() {
                    let y = r.y + i as u16;
                    let row = if i == *sel { l.sel[0] } else { text };
                    cv.fill(Rect { x: r.x, y, w: r.w, h: 1 }, row);
                    let tst = if i == *sel {
                        row
                    } else if *set {
                        on_st
                    } else {
                        dim
                    };
                    let x = cv.put(r.x, y, if *set { "[x] " } else { "[ ] " }, tst, lim);
                    let colour = match key.as_str() {
                        "kind" => "blue",
                        "mode" => "yellow",
                        "owner" => "orange",
                        "group" => "teal",
                        "size" => "cyan",
                        _ => "purple",
                    };
                    let lst = if i == *sel { row } else { tint(l, colour, text, text.bg) };
                    cv.put(x, y, lab, lst, lim);
                    let rank = rank_order.iter().position(|k| k == key).map_or(0, |i| i + 1);
                    let rtxt = format!("importance {rank}");
                    cv.put(lim.saturating_sub(str_width(&rtxt) as u16 + 1), y, &rtxt, if i == *sel { row } else { dim }, lim);
                }
                hints(cv, l, r.x, r.y + all.len() as u16 + 1, lim, &[("Space", "tick"), ("J/K", "move column"), ("[/]", "more/less important"), ("j/k", "choose"), ("Esc", "close")]);
            }
            Dialog::Settings { tab, sel } => {
                use crate::config::{DEFS, Kind, TABS};
                let rows: Vec<&crate::config::Def> = DEFS.iter().filter(|d| d.tab == *tab).collect();
                let tall = (0..TABS.len()).map(|t| DEFS.iter().filter(|d| d.tab == t).count()).max().unwrap_or(1) as u16;
                let lw = DEFS.iter().map(|d| str_width(d.label)).max().unwrap_or(20) as u16;
                let r = self.popup(cv, l, (w, h), (lw + 52, tall + 8), "Settings");
                let lim = r.x + r.w;
                let on_st = Style { fg: l.theme.color("green").or(text.fg), ..text };
                let dim = Style { bg: l.popup.bg, ..l.count };
                // the tabs, in the middle: the open one bright, the others on the field's background
                // (the chips of the program's own tab bar: the open one in the footer's label colour, the others in its key colour, a hairline between)
                let chips: Vec<String> = TABS.iter().enumerate().map(|(i, name)| format!("  {} {name}  ", i + 1)).collect();
                let total = chips.iter().map(|c| str_width(c)).sum::<usize>() as u16 + chips.len().saturating_sub(1) as u16;
                let mut x = r.x + r.w.saturating_sub(total) / 2;
                for (i, chip) in chips.iter().enumerate() {
                    let st = if i == *tab { l.footer_label } else { l.footer_key };
                    if i > 0 {
                        x = hairline(cv, x, r.y, l.popup.bg, &st, lim);
                    }
                    x = cv.put(x, r.y, chip, st, lim);
                }
                let vcol = r.x + 1 + lw + 2;
                for (i, d) in rows.iter().enumerate() {
                    let y = r.y + 2 + i as u16;
                    let row = if i == *sel { l.sel[0] } else { text };
                    cv.fill(Rect { x: r.x, y, w: r.w, h: 1 }, row);
                    let v = self.cfg.get(d.id);
                    let fixed = self.cfg.fixed.iter().any(|f| f == d.key());
                    let colour = if d.id == "notifications" { LEVELS[self.cfg.notify_min.min(5)].3 } else { "yellow" };
                    let lst = if i == *sel { row } else { text };
                    if let Kind::Bool = d.kind {
                        let tst = if i == *sel {
                            row
                        } else if v == "on" {
                            on_st
                        } else {
                            dim
                        };
                        // the tick stands in the column of the values
                        cv.put(r.x + 1, y, d.label, lst, lim);
                        cv.put(vcol + 2, y, if v == "on" { "[x]" } else { "[ ]" }, tst, lim);
                    } else {
                        cv.put(r.x + 1, y, d.label, lst, lim);
                        let vst = if i == *sel { row } else { tint(l, colour, text, text.bg) };
                        let ast = if i == *sel { row } else { dim };
                        let x = cv.put(vcol, y, "\u{2039} ", ast, lim);
                        let x = cv.put(x, y, &v, vst, lim);
                        cv.put(x, y, " \u{203a}", ast, lim);
                    }
                    // when it takes effect, or that config.toml has it
                    let note = if fixed {
                        "(config.toml)".to_string()
                    } else if !d.when.is_empty() {
                        format!("{} \u{f021}", d.when)
                    } else {
                        String::new()
                    };
                    if !note.is_empty() {
                        let nx = lim.saturating_sub(str_width(&note) as u16 + 1);
                        // the note in colour: orange for what waits, the dim colour for what config.toml fixes
                        let nst = if fixed {
                            Style { bg: row.bg, ..l.count }
                        } else if i == *sel {
                            row
                        } else {
                            tint(l, "orange", text, text.bg)
                        };
                        cv.put(nx, y, &note, nst, lim);
                    }
                }
                // what the row is for
                if let Some(d) = rows.get(*sel) {
                    cv.put(r.x, r.y + 3 + tall, &truncate(d.help, r.w as usize), dim, lim);
                }
                hints(cv, l, r.x, r.y + 5 + tall, lim, &[("j/k", "choose"), ("h/l", "change"), ("Tab", "next tab"), ("Esc", "close")]);
            }
            Dialog::Owner { paths, users, groups, user, group, members, focus, open, .. } => {
                let title = format!("Owner · {} item(s)", paths.len());
                let r = self.popup(cv, l, (w, h), (48, 7), &title);
                let lim = r.x + r.w;
                let fx = r.x + 8;
                let fw = lim.saturating_sub(fx);
                for (row, (lab, name)) in [("Group", &groups[*group]), ("User", &users[*user])].iter().enumerate() {
                    let y = r.y + row as u16 * 2;
                    cv.put(r.x, y, lab, text, lim);
                    let st = if *focus == row { l.sel[0] } else { l.input };
                    cv.fill(Rect { x: fx, y, w: fw, h: 1 }, st);
                    cv.put(fx + 1, y, name, st, lim.saturating_sub(2));
                    cv.put(lim.saturating_sub(2), y, "▾", st, lim);
                }
                // OK / Cancel as buttons, the focused one lit
                let lit_key = Style { fg: l.footer_key.bg, bg: l.footer_key.fg, ..l.footer_key };
                let ok = if *focus == 2 { lit_key } else { l.footer_key };
                let cancel = if *focus == 3 { lit_key } else { l.footer_key };
                let by = r.y + 4;
                let bx = r.x + (r.w.saturating_sub(18)) / 2;
                let x = cv.put(bx, by, "   OK   ", ok, lim);
                let x = cv.put(x, by, "  ", text, lim);
                cv.put(x, by, " Cancel ", cancel, lim);
                // the open drop-down, over what is below its field
                if let Some((q, sel)) = open {
                    let names = if *focus == 0 { groups } else { users };
                    let ql = q.to_lowercase();
                    let m: Vec<&String> = names.iter().filter(|n| n.to_lowercase().contains(&ql) && (*focus == 0 || members.contains(n))).collect();
                    let y0 = r.y + *focus as u16 * 2 + 1;
                    let rows = (m.len() as u16).clamp(1, 10);
                    let bx = Rect { x: fx, y: y0, w: fw, h: rows + 1 };
                    cv.fill(bx, l.popup_border);
                    let qline = if q.is_empty() { "type to filter".to_string() } else { format!("› {q}") };
                    cv.put(fx + 1, y0, &qline, Style { bg: l.popup_border.bg, ..l.count }, lim);
                    let start = sel.saturating_sub(rows as usize - 1);
                    for (i, n) in m.iter().enumerate().skip(start).take(rows as usize) {
                        let y = y0 + 1 + (i - start) as u16;
                        let st = if i == *sel { l.sel[0] } else { l.rows[i % 2] };
                        cv.fill(Rect { x: fx, y, w: fw, h: 1 }, st);
                        cv.put(fx + 1, y, n, st, lim);
                    }
                    if m.is_empty() {
                        cv.put(fx + 1, y0 + 1, "(no match)", Style { bg: l.popup_border.bg, ..l.count }, lim);
                    }
                }
            }
            Dialog::Mode { paths, value, cur, base, is_dir, bits, focus, .. } => {
                let title = format!("Permissions · {} item(s)", paths.len());
                let r = self.popup(cv, l, (w, h), (56, 11), &title);
                let lim = r.x + r.w;
                let valid = fsx::parse_mode(value, *base, *is_dir).is_ok();
                // the field (octal, or symbolic: u+x,g-w,o=r)
                let x = cv.put(r.x, r.y, "Mode  ", text, lim);
                // the field, then the mode it reads as, in the listing's colours
                let field = Rect { x, y: r.y, w: lim.saturating_sub(x).saturating_sub(13), h: 1 };
                {
                    let kind = if *is_dir { 'd' } else { '-' };
                    let m = *bits;
                    let mut ms = String::from(kind);
                    for (i, c) in "rwxrwxrwx".chars().enumerate() {
                        let bit = 0o400 >> i;
                        let mut ch = if m & bit != 0 { c } else { '-' };
                        if i == 2 && m & 0o4000 != 0 {
                            ch = if m & 0o100 != 0 { 's' } else { 'S' };
                        }
                        if i == 5 && m & 0o2000 != 0 {
                            ch = if m & 0o010 != 0 { 's' } else { 'S' };
                        }
                        if i == 8 && m & 0o1000 != 0 {
                            ch = if m & 0o001 != 0 { 't' } else { 'T' };
                        }
                        ms.push(ch);
                    }
                    put_mode(cv, l, lim.saturating_sub(10), r.y, &ms, text, lim);
                }
                let fst = if valid { l.input } else { Style { fg: l.theme.color("red").or(l.input.fg), ..l.input } };
                cv.fill(field, fst);
                let mut fx = field.x;
                let chars: Vec<char> = value.chars().collect();
                for (i, ch) in chars.iter().enumerate() {
                    let st = if *focus == 0 && i == *cur { Style { attrs: crossterm::style::Attributes::from(Attribute::Reverse), ..fst } } else { fst };
                    let mut b = [0u8; 4];
                    fx = cv.put(fx, field.y, ch.encode_utf8(&mut b), st, lim);
                }
                if *focus == 0 && *cur >= chars.len() {
                    cv.put(fx, field.y, " ", Style { attrs: crossterm::style::Attributes::from(Attribute::Reverse), ..fst }, lim);
                }
                // the ticks
                // the ticks, coloured as `rwx` is everywhere: read yellow, write red, exec green; the rows
                // as the owner (orange), group (teal) and others (purple) columns; the special bits magenta
                let dim = Style { bg: l.popup.bg, ..l.count };
                let col = |c: u16| r.x + 10 + c * 12;
                let colours = ["yellow", "red", "green"];
                for (c, lab) in ["read", "write", "exec"].iter().enumerate() {
                    cv.put(col(c as u16), r.y + 2, lab, tint(l, colours[c], text, text.bg), lim);
                }
                let tick = |cv: &mut Canvas, x: u16, y: u16, i: usize, colour: &str| {
                    let set = bits & MODE_BITS[i] != 0;
                    let st = if *focus == i + 1 {
                        l.sel[0]
                    } else if set {
                        tint(l, colour, text, text.bg)
                    } else {
                        dim
                    };
                    cv.put(x, y, if set { "[x]" } else { "[ ]" }, st, lim);
                };
                for (row, (who, wc)) in [("owner", "orange"), ("group", "teal"), ("others", "purple")].iter().enumerate() {
                    let y = r.y + 3 + row as u16;
                    cv.put(r.x, y, who, tint(l, wc, text, text.bg), lim);
                    for (c, colour) in colours.iter().enumerate() {
                        tick(cv, col(c as u16), y, row * 3 + c, colour);
                    }
                }
                let y = r.y + 6;
                cv.put(r.x, y, "special", tint(l, "magenta", text, text.bg), lim);
                for (c, lab) in ["setuid", "setgid", "sticky"].iter().enumerate() {
                    let x = col(c as u16);
                    tick(cv, x, y, 9 + c, "magenta");
                    cv.put(x + 4, y, lab, dim, lim);
                }
                hints(cv, l, r.x, r.y + 8, lim, &[("Enter", "ok"), ("Tab", "switch"), ("Space", "tick"), ("Esc", "cancel")]);
            }
            Dialog::Input { value, cur, action: InputAction::Shell, .. } => {
                // the command line: one row over the button bar, `dir $ command`
                let y = h.saturating_sub(2);
                cv.fill(Rect { x: 0, y, w, h: 1 }, l.input);
                let dir = self.p().dir().map(fsx::tilde).unwrap_or_default();
                let prompt = format!(" {} $ ", truncate(&dir, (w / 3) as usize));
                let px = cv.put(0, y, &prompt, tint(l, "green", l.input, l.input.bg), w);
                let chars: Vec<char> = value.chars().collect();
                let room = w.saturating_sub(px + 1) as usize;
                let start = cur.saturating_sub(room.saturating_sub(1));
                let mut x = px;
                for (i, ch) in chars.iter().enumerate().skip(start) {
                    let st = if i == *cur { Style { attrs: crossterm::style::Attributes::from(Attribute::Reverse), ..l.input } } else { l.input };
                    let mut b = [0u8; 4];
                    x = cv.put(x, y, ch.encode_utf8(&mut b), st, w);
                }
                if *cur >= chars.len() {
                    cv.put(x, y, " ", Style { attrs: crossterm::style::Attributes::from(Attribute::Reverse), ..l.input }, w);
                }
                // what Tab offers, on the row above, the chosen one lit; it scrolls to keep that one in view
                if let Some(c) = &self.comp
                    && y > 0
                {
                    let names: Vec<String> = c
                        .cands
                        .iter()
                        .map(|n| {
                            n.rsplit('/')
                                .find(|s| !s.is_empty())
                                .map(|s| if n.ends_with('/') { format!("{s}/") } else { s.to_string() })
                                .unwrap_or_else(|| n.clone())
                        })
                        .collect();
                    let widths: Vec<usize> = names.iter().map(|n| str_width(n) + 2).collect();
                    let chosen = c.idx.unwrap_or(0);
                    let room = w.saturating_sub(2) as usize;
                    let mut from = 0;
                    while from < chosen && widths[from..=chosen].iter().sum::<usize>() > room {
                        from += 1;
                    }
                    cv.fill(Rect { x: 0, y: y - 1, w, h: 1 }, l.popup);
                    let mut x = 1;
                    for (i, n) in names.iter().enumerate().skip(from) {
                        if x as usize + widths[i] > w as usize {
                            break;
                        }
                        let st = if c.idx == Some(i) { l.sel[0] } else { l.footer_label };
                        x = cv.put(x, y - 1, &format!(" {n} "), st, w);
                        x += 0;
                    }
                }
            }
            Dialog::Input { title, value, cur, .. } => {
                let pw = (w * 2 / 3).max(40);
                let r = self.popup(cv, l, (w, h), (pw, 5), title);
                let field = Rect { x: r.x, y: r.y, w: r.w, h: 1 };
                cv.fill(field, l.input);
                // the end of a long value stays visible
                let chars: Vec<char> = value.chars().collect();
                let start = cur.saturating_sub(field.w as usize - 1);
                let mut x = field.x;
                for (i, ch) in chars.iter().enumerate().skip(start) {
                    let st = if i == *cur { Style { attrs: crossterm::style::Attributes::from(Attribute::Reverse), ..l.input } } else { l.input };
                    let mut b = [0u8; 4];
                    x = cv.put(x, field.y, ch.encode_utf8(&mut b), st, field.x + field.w);
                }
                if *cur >= chars.len() {
                    cv.put(x, field.y, " ", Style { attrs: crossterm::style::Attributes::from(Attribute::Reverse), ..l.input }, field.x + field.w);
                }
                hints(cv, l, r.x, r.y + 2, r.x + r.w, &[("Enter", "ok"), ("Esc", "cancel"), ("C-u", "clear")]);
            }
            Dialog::Confirm { title, lines, .. } => {
                let pw = lines.iter().map(|s| str_width(s) as u16).max().unwrap_or(20).max(30) + 6;
                let r = self.popup(cv, l, (w, h), (pw, lines.len() as u16 + 4), title);
                for (i, s) in lines.iter().enumerate() {
                    cv.put(r.x, r.y + i as u16, s, text, r.x + r.w);
                }
                hints(cv, l, r.x, r.y + lines.len() as u16 + 1, r.x + r.w, &[("y", "yes"), ("n", "no")]);
            }
            Dialog::Conflict { target, .. } => {
                let msg = format!("{} exists", fsx::tilde(target));
                let pw = (str_width(&msg) as u16 + 6).max(56);
                let r = self.popup(cv, l, (w, h), (pw, 6), "The target exists");
                cv.put(r.x, r.y, &msg, text, r.x + r.w);
                cv.put(r.x, r.y + 1, "upper case (O S R): the same for all the rest", Style { bg: l.popup.bg, ..l.count }, r.x + r.w);
                hints(cv, l, r.x, r.y + 3, r.x + r.w, &[("o", "overwrite"), ("s", "skip"), ("r", "keep both"), ("c", "cancel")]);
            }
            Dialog::Pick { title, items, cells, query, sel, typing } => {
                // a list of columns: each column as wide as its widest cell, so they stand one under another
                let ncol = cells.iter().map(Vec::len).max().unwrap_or(0);
                let col_w: Vec<usize> = (0..ncol).map(|j| cells.iter().filter_map(|r| r.get(j)).map(|(t, _)| str_width(t)).max().unwrap_or(0)).collect();
                let cells_w: usize = col_w.iter().map(|w| w + 2).sum();
                let pw = if cells.is_empty() {
                    items.iter().map(|(s, _)| str_width(s) as u16).max().unwrap_or(20).max(46) + 10
                } else {
                    (cells_w as u16 + 6).max(46)
                };
                let shown = pick_filter(items, query);
                let n = shown.len().min((h as usize).saturating_sub(10)).max(1);
                let r = self.popup(cv, l, (w, h), (pw, n as u16 + 6), title);
                let lim = r.x + r.w;
                // the search field, as the panels have it
                let badge = Style { bg: l.input.bg, ..l.prompt };
                let x = cv.put_search_badge(r.x, r.y, badge, lim);
                let x = hairline(cv, x, r.y, l.popup.bg, &l.input, lim);
                cv.fill(Rect { x, y: r.y, w: lim.saturating_sub(x), h: 1 }, l.input);
                if query.is_empty() {
                    if !*typing {
                        cv.put(x + 1, r.y, "/ or C-f to filter", Style { bg: l.input.bg, ..l.count }, lim);
                    }
                } else {
                    cv.put(x + 1, r.y, query, l.input, lim);
                }
                if *typing {
                    let caret = Style { attrs: crossterm::style::Attributes::from(Attribute::Reverse), ..l.input };
                    cv.put(x + 1 + str_width(query) as u16, r.y, " ", caret, lim);
                }
                if shown.is_empty() {
                    cv.put(r.x + 1, r.y + 2, "[no matches]", l.count, lim);
                }
                let start = sel.saturating_sub(n.saturating_sub(1));
                for (row, &i) in shown.iter().enumerate().skip(start).take(n) {
                    let y = r.y + 2 + (row - start) as u16;
                    let st = if row == *sel { l.sel[0] } else { l.rows[row % 2] };
                    cv.fill(Rect { x: r.x, y, w: r.w, h: 1 }, st);
                    match cells.get(i).filter(|c| !c.is_empty()) {
                        Some(cs) => {
                            // each cell in its colour, padded to its column; the chosen row keeps them too — only its background says it is chosen
                            let mut x = r.x + 1;
                            for (j, (t, colour)) in cs.iter().enumerate() {
                                let cst = if colour.is_empty() { st } else { tint(l, colour, st, st.bg) };
                                cv.put(x, y, t, cst, lim);
                                x += col_w.get(j).copied().unwrap_or(0) as u16 + 2;
                            }
                        }
                        None => {
                            cv.put(r.x, y, &items[i].0, st, lim);
                        }
                    }
                }
                let by = r.y + 2 + n as u16 + 1;
                if *typing {
                    hints(cv, l, r.x, by, lim, &[("Enter", "done"), ("Esc", "keys"), ("C-u", "clear")]);
                } else {
                    // the keys of the item chosen, as buttons below; the title above is only the title
                    let key_names: std::collections::HashMap<char, String> = items
                        .iter()
                        .flat_map(|(_, it)| {
                            if let MenuItem::Plugin(_, _, k, _) = it { k.iter().map(|k| (k.key, k.key.to_string())).collect::<Vec<_>>() } else { Vec::new() }
                        })
                        .collect();
                    let mut b: Vec<(&str, &str)> = match shown.get(*sel).map(|&i| &items[i].1) {
                        Some(MenuItem::Bookmark(_)) => vec![("Enter", "go"), ("o", "other panel"), ("d", "delete"), ("r", "rename")],
                        Some(MenuItem::BookmarkDelete(_)) => vec![("Enter", "delete")],
                        Some(MenuItem::BookmarkRenameAsk(_)) => vec![("Enter", "rename")],
                        Some(MenuItem::OpenWith { .. }) => vec![("Enter", "open"), ("d", "default for the extension")],
                        Some(MenuItem::Builtin(_) | MenuItem::Action(_) | MenuItem::Peer(_)) => vec![("Enter", "run")],
                        Some(MenuItem::Plugin(_, _, keys, enter)) => {
                            let mut v = vec![("Enter", enter.as_str())];
                            v.extend(keys.iter().map(|k| (key_names.get(&k.key).map_or("?", |n| n.as_str()), k.label.as_str())));
                            v
                        }
                        _ => vec![("Enter", "go")],
                    };
                    b.push(("/", "filter"));
                    b.push(("Esc", "close"));
                    hints(cv, l, r.x, by, lim, &b);
                }
            }
            Dialog::Menu { title, items, sel } => {
                let pw = items.iter().map(|(s, _)| str_width(s) as u16).max().unwrap_or(20).max(38) + 10;
                let n = items.len().min(h as usize - 7);
                let r = self.popup(cv, l, (w, h), (pw, n as u16 + 4), title);
                let start = sel.saturating_sub(n.saturating_sub(1));
                for (i, (label, _)) in items.iter().enumerate().skip(start).take(n) {
                    let y = r.y + (i - start) as u16;
                    let st = if i == *sel { l.sel[0] } else { l.rows[i % 2] };
                    cv.fill(Rect { x: r.x, y, w: r.w, h: 1 }, st);
                    cv.put(r.x, y, label, st, r.x + r.w);
                }
                hints(cv, l, r.x, r.y + n as u16 + 1, r.x + r.w, &[("j/k", "move"), ("Enter", "pick"), ("Esc", "close")]);
            }
            Dialog::Info { title, rows } => {
                let vw = |r: &InfoRow| r.value.iter().map(|(t, _)| str_width(t)).sum::<usize>();
                let pw = rows.iter().map(vw).max().unwrap_or(20).max(30) as u16 + 14;
                let r = self.popup(cv, l, (w, h), (pw, rows.len() as u16 + 4), title);
                let lim = r.x + r.w;
                for (i, row) in rows.iter().enumerate() {
                    let y = r.y + i as u16;
                    // every label in the one colour: blue
                    let lc = "blue";
                    cv.put(r.x, y, row.label, tint(l, lc, text, text.bg), lim);
                    let mut x = r.x + 10;
                    for (t, colour) in &row.value {
                        x = if *colour == "mode" { put_mode(cv, l, x, y, t, text, lim) } else { cv.put(x, y, t, tint(l, colour, text, text.bg), lim) };
                    }
                }
                hints(cv, l, r.x, r.y + rows.len() as u16 + 1, lim, &[("any key", "close")]);
            }
            Dialog::Message { title, lines } => {
                let pw = lines.iter().map(|s| str_width(s) as u16).max().unwrap_or(20).max(30) + 6;
                let n = lines.len().min(h as usize - 7);
                let r = self.popup(cv, l, (w, h), (pw, n as u16 + 4), title);
                for (i, s) in lines.iter().take(n).enumerate() {
                    cv.put(r.x, r.y + i as u16, s, text, r.x + r.w);
                }
                hints(cv, l, r.x, r.y + n as u16 + 1, r.x + r.w, &[("any key", "close")]);
            }
        }
    }

    /// A key as shown (a group's keys, `t n`, are shown as they are).
    pub(super) fn show_key(&self, text: &str) -> String {
        if text.contains(' ') { text.to_string() } else { key_label(text) }
    }

    /// Where a command sits in the key groups (`t n`).
    pub(super) fn seq_of(&self, name: &str) -> Option<String> {
        self.keymap.btns.iter().find(|b| matches!(&b.what, What::Command(n) if n == name)).map(|b| match b.sub {
            Some(s) => format!("{} {s} {}", b.group, b.key),
            None => format!("{} {}", b.group, b.key),
        })
    }

    /// The help's rows: the built-in keys, then the user actions that have a key.
    pub(super) fn help_items(&self) -> Vec<(String, String)> {
        let mut v: Vec<(String, String)> = HELP_KEYS.iter().map(|(k, d)| (k.to_string(), d.to_string())).collect();
        // the groups that are not the app's (git, remote, a plugin's own): made from the map of the keys, where the buttons are
        for (g, text) in self.group_help_lines() {
            if !GROUPS.iter().any(|(c, _, _)| g.starts_with(*c)) {
                v.push((g, text));
            }
        }
        // the commands `[keys]` moved
        for (n, u, c) in &self.cmdkeys {
            if u != c {
                v.push((self.show_key(&u.text), format!("{n} (moved from {})", self.seq_of(n).unwrap_or_else(|| self.show_key(&c.text)))));
            }
        }
        for a in &self.actions {
            if let Some(k) = &a.key {
                let src = if a.source == "config" { String::new() } else { format!(" ({})", a.source) };
                v.push((self.show_key(&k.text), format!("{}{src}", a.title)));
            }
        }
        v
    }

    /// The help, as the Lua plugins draw theirs: every row in its stripe's background across the whole
    /// width, the selected one brighter; j / k scroll it.
    pub(super) fn draw_help(&mut self, cv: &mut Canvas, l: &Look, w: u16, h: u16) {
        let items = self.help_items();
        let kw = items.iter().map(|(k, _)| str_width(k)).max().unwrap_or(10) as u16;
        let dw = items.iter().map(|(_, d)| str_width(d)).max().unwrap_or(10) as u16;
        let r = self.popup(cv, l, (w, h), (kw + dw + 9, items.len() as u16 + 3), "Keys");
        let rows = r.h as usize;
        self.help_sel = self.help_sel.min(items.len().saturating_sub(1));
        if self.help_sel < self.help_off {
            self.help_off = self.help_sel;
        } else if self.help_sel >= self.help_off + rows {
            self.help_off = self.help_sel + 1 - rows;
        }
        for (row, (i, (k, d))) in items.iter().enumerate().skip(self.help_off).take(rows).enumerate() {
            let y = r.y + row as u16;
            let stripe = i % 2;
            let (ks, ds) = if i == self.help_sel { (l.sel[stripe], l.sel[stripe]) } else { (l.help_key[stripe], l.help_desc[stripe]) };
            // the whole row, padding included, in the row's background
            cv.fill(Rect { x: r.x - 1, y, w: r.w + 2, h: 1 }, ds);
            cv.fill(Rect { x: r.x - 1, y, w: kw + 2, h: 1 }, ks);
            cv.put(r.x, y, k, ks, r.x + kw);
            cv.put(r.x + kw + 2, y, d, ds, r.x + r.w);
        }
        // where in the list, on the bottom edge
        let pos = format!(" {}/{} ", self.help_sel + 1, items.len());
        let pw = str_width(&pos) as u16;
        cv.put(r.x + r.w + 1 - pw, r.y + r.h, &pos, l.counter, r.x + r.w + 1);
    }
}
