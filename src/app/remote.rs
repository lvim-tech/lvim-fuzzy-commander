//! The remote side of the panels: the plugin client, the sync of the remote tabs, the jobs that copy, move and delete over it.

use super::*;

impl App {
    /// The client of the remote plugin (the plugin is written into the shared directory first, as the others are).
    pub(super) fn remote_client(&mut self) -> &mut lvim_fuzzy_plugin::Remote {
        if self.remote.is_none() {
            let r = lvim_fuzzy_plugin::Remote::load(&crate::config::plugin_roots(), "lvim-fuzzy-commander", &self.cfg.plugins, self.wake_tx.clone());
            self.remote = Some(r);
            // what the plugin says of its places (the kind of each, and the way in over ssh where it has one); and it tidies its cache of copies
            let r = self.remote.as_mut().expect("just made");
            self.place_info = r
                .ask("places", serde_json::json!({}), std::time::Duration::from_secs(5))
                .ok()
                .and_then(|v| v["places"].as_object().cloned())
                .map(|o| o.into_iter().collect())
                .unwrap_or_default();
            let _ = r.call("prune", serde_json::json!({}));
        }
        self.remote.as_mut().expect("just made")
    }

    /// A panel that shows a remote directory asks the plugin for it (`reload` only says it wants it).
    pub(super) fn remote_sync(&mut self) {
        for i in 0..2 {
            if !self.panels[i].remote_want {
                continue;
            }
            self.panels[i].remote_want = false;
            let Some((remote, path)) = self.panels[i].remote().map(|(r, p)| (r.to_string(), p.to_string())) else { continue };
            let ctx = serde_json::json!({"remote": remote, "path": path});
            match self.remote_client().call("list", ctx) {
                Ok(tag) => {
                    self.panels[i].remote_tag = Some(tag);
                    self.remote_tasks.insert(tag, RemoteTask::List);
                }
                Err(e) => self.panels[i].set_remote_error(e),
            }
        }
    }

    /// The answers of the remote plugin: a directory listed, the remotes known.
    pub(super) fn pump_remote(&mut self) {
        let Some(r) = self.remote.as_mut() else { return };
        for (tag, result) in r.poll() {
            match self.remote_tasks.remove(&tag) {
                Some(RemoteTask::List) => {
                    // a panel's directory, or the folder the quick view shows
                    let idx = (0..2).find(|&i| self.panels[i].remote_tag == Some(tag));
                    let quick = idx.is_none() && self.pv_panel.as_ref().is_some_and(|(_, p)| p.remote_tag == Some(tag));
                    if idx.is_none() && !quick {
                        continue;
                    }
                    let p: &mut Panel = match idx {
                        Some(i) => &mut self.panels[i],
                        None => &mut self.pv_panel.as_mut().expect("checked").1,
                    };
                    p.remote_tag = None;
                    let mut failed = None;
                    match result {
                        Ok(v) => {
                            // the engine may say which directory it really listed (`~` is the home on sftp): that is the path now
                            if let Some(real) = v["path"].as_str()
                                && let Place::Remote { remote, .. } = p.place.clone()
                            {
                                p.place = Place::Remote { remote, path: real.to_string() };
                            }
                            p.set_remote_entries(lvim_fuzzy_plugin::remote::entries(&v));
                            if quick {
                                p.entries.retain(|e| !e.is_parent());
                                p.refilter();
                                p.cursor = usize::MAX;
                            }
                        }
                        Err(e) => {
                            // (a login that is refused is the plugin's to ask a password for: what reaches here is the end of it)
                            p.set_remote_error(e.clone());
                            failed = Some(e);
                        }
                    }
                    if let (Some(e), false) = (failed, quick) {
                        self.toast(format!("remote: {e}"), true);
                    }
                }
                Some(RemoteTask::Users { remote, paths, owner }) => match result {
                    Ok(v) => self.owner_dialog_remote(remote, paths, owner, &v),
                    Err(e) => self.toast(format!("the users of the remote machine: {e}"), true),
                },
                None => {}
            }
        }
    }

    /// The owner dialog of remote paths, made of the remote machine's own real users and groups.
    pub(super) fn owner_dialog_remote(&mut self, remote: String, paths: Vec<String>, owner: (u32, u32), answer: &serde_json::Value) {
        let mut ids = RemoteIds { remote, ..Default::default() };
        let mut users: Vec<String> = Vec::new();
        let mut groups: Vec<String> = Vec::new();
        for u in answer["users"].as_array().into_iter().flatten() {
            let (Some(n), Some(uid)) = (u["name"].as_str(), u["uid"].as_u64()) else { continue };
            ids.users.push((n.to_string(), uid as u32, u["gid"].as_u64().unwrap_or(0) as u32));
            if u["real"].as_bool().unwrap_or(false) {
                users.push(n.to_string());
            }
        }
        for g in answer["groups"].as_array().into_iter().flatten() {
            let (Some(n), Some(gid)) = (g["name"].as_str(), g["gid"].as_u64()) else { continue };
            let members: Vec<String> = g["members"].as_array().into_iter().flatten().filter_map(|m| m.as_str().map(str::to_string)).collect();
            ids.groups.push((n.to_string(), gid as u32, members));
            if g["real"].as_bool().unwrap_or(false) {
                groups.push(n.to_string());
            }
        }
        // the entry's own owner, by the remote's names, is always there (a service account owning the file, say)
        let cu = ids.users.iter().find(|(_, uid, _)| *uid == owner.0).map(|(n, _, _)| n.clone()).unwrap_or_else(|| owner.0.to_string());
        let cg = ids.groups.iter().find(|(_, gid, _)| *gid == owner.1).map(|(n, _, _)| n.clone()).unwrap_or_else(|| owner.1.to_string());
        if !users.contains(&cu) {
            users.insert(0, cu.clone());
        }
        if !groups.contains(&cg) {
            groups.insert(0, cg.clone());
        }
        if users.is_empty() || groups.is_empty() {
            self.toast("the remote machine has no users or groups to choose from", true);
            return;
        }
        let user = users.iter().position(|u| u == &cu).unwrap_or(0);
        let group = groups.iter().position(|g| g == &cg).unwrap_or(0);
        let members = ids.members(&groups[group]);
        self.dialog = Some(Dialog::Owner {
            paths: paths.into_iter().map(PathBuf::from).collect(),
            users,
            groups,
            user,
            group,
            members,
            remote: Some(ids),
            focus: 0,
            open: None,
        });
    }

    /// The plugin reads its settings again (after a connection was made, changed or deleted).
    pub(super) fn remote_reset(&mut self) {
        if let Some(mut r) = self.remote.take() {
            r.stop();
        }
        self.remote_tasks.clear();
    }

    /// The shell line (`xfer` verbs chained) as a job, its progress read from what it prints.
    pub(super) fn remote_job(&mut self, kind: JobKind, label: String, steps: Vec<Vec<String>>, then: Option<String>) -> Option<u32> {
        // the plugin makes the line that runs its `xfer` verbs, and says which environment it runs in (its settings, with the passwords it was
        // given): the passwords are in the environment, never in the line, which `ps` shows
        let v = match self.remote_client().ask("xfer_line", serde_json::json!({"steps": steps, "env": true}), std::time::Duration::from_secs(5)) {
            Ok(v) => v,
            Err(e) => {
                self.toast(format!("remote: {e}"), true);
                return None;
            }
        };
        let mut line = v["line"].as_str().unwrap_or_default().to_string();
        if let Some(t) = then {
            line.push_str(" && ");
            line.push_str(&t);
        }
        // what the plugin says the job needs in its environment (its settings, with the passwords)
        let env: Vec<(String, String)> =
            v["env"].as_object().map(|o| o.iter().filter_map(|(k, x)| x.as_str().map(|s| (k.clone(), s.to_string()))).collect()).unwrap_or_default();
        let job = wake_on(ops::start_remote(kind, line, env, label), self.wake_tx.clone());
        Some(self.add_job(job))
    }

    /// Copy or move between a remote panel and a local one: the files go through the plugin's `get` / `put`; a move removes
    /// the source after the copy went well. Between two remotes there is no relay yet.
    pub(super) fn remote_copy_move(&mut self, mv: bool) {
        let (src_remote, dst_remote) = (self.p().remote().is_some(), self.other().remote().is_some());
        if src_remote && dst_remote {
            let items = self.remote_items();
            if items.is_empty() {
                return;
            }
            let (Some((r1, _)), Some((r2, d2))) =
                (self.p().remote().map(|(r, p)| (r.to_string(), p.to_string())), self.other().remote().map(|(r, p)| (r.to_string(), p.to_string())))
            else {
                return;
            };
            self.relay_remote(&r1, &items, &r2, &d2, mv);
            return;
        }
        let kind = if mv { JobKind::Move } else { JobKind::Copy };
        if src_remote {
            let Some(dest) = self.other().dir().map(Path::to_path_buf) else {
                self.toast("the other panel is not a directory", true);
                return;
            };
            let Some((remote, _)) = self.p().remote().map(|(r, p)| (r.to_string(), p.to_string())) else { return };
            let items: Vec<(String, bool)> = {
                let p = self.p();
                let names: Vec<String> = if p.marked.is_empty() {
                    p.current().filter(|e| !e.is_parent()).map(|e| e.name.clone()).into_iter().collect()
                } else {
                    p.marked.iter().cloned().collect()
                };
                p.entries.iter().filter(|e| names.contains(&e.name)).filter_map(|e| p.remote_path_of(e).map(|rp| (rp, e.is_dir()))).collect()
            };
            if items.is_empty() {
                return;
            }
            let mut steps: Vec<Vec<String>> = Vec::new();
            for (path, dir) in &items {
                let name = path.trim_end_matches('/').rsplit('/').next().unwrap_or("x");
                steps.push(vec!["get".into(), remote.clone(), path.clone(), dest.join(name).to_string_lossy().into_owned()]);
                if mv {
                    let mut rm = vec!["rm".into(), remote.clone(), path.clone()];
                    if *dir {
                        rm.push("dir".into());
                    }
                    steps.push(rm);
                }
            }
            let label = if items.len() == 1 { items[0].0.rsplit('/').next().unwrap_or("").to_string() } else { format!("{} items", items.len()) };
            self.remote_job(kind, label, steps, None);
        } else {
            let Some((remote, dir)) = self.other().remote().map(|(r, p)| (r.to_string(), p.to_string())) else { return };
            let src = self.p().targets();
            if src.is_empty() {
                return;
            }
            let mut steps: Vec<Vec<String>> = Vec::new();
            for s in &src {
                let name = s.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                steps.push(vec!["put".into(), remote.clone(), crate::panel::remote_join(&dir, &name), s.to_string_lossy().into_owned()]);
            }
            let then =
                mv.then(|| format!("rm -rf -- {}", src.iter().map(|s| lvim_fuzzy_plugin::types::quote(&s.to_string_lossy())).collect::<Vec<_>>().join(" ")));
            let label =
                if src.len() == 1 { src[0].file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default() } else { format!("{} items", src.len()) };
            self.remote_job(kind, label, steps, then);
        }
    }

    /// Copy or move remote files to another remote (or into another directory of the same one) through a temporary copy on this machine:
    /// each is downloaded, uploaded, and the temporary copy removed; a move removes the source when both went well.
    pub(super) fn relay_remote(&mut self, src_remote: &str, items: &[(String, bool)], dst_remote: &str, dst_dir: &str, mv: bool) {
        let dir = self
            .remote_client()
            .ask("cache_dir", serde_json::json!({}), std::time::Duration::from_secs(5))
            .ok()
            .and_then(|v| v["path"].as_str().map(PathBuf::from));
        let Some(dir) = dir else {
            self.toast("remote: the plugin does not say where its cache is", true);
            return;
        };
        let tmp = dir.join("files").join(format!("relay-{}-{}", std::process::id(), self.next_job));
        let mut steps: Vec<Vec<String>> = Vec::new();
        for (path, dir) in items {
            let name = path.trim_end_matches('/').rsplit('/').next().unwrap_or("x").to_string();
            let local = tmp.join(&name).to_string_lossy().into_owned();
            steps.push(vec!["get".into(), src_remote.to_string(), path.clone(), local.clone()]);
            steps.push(vec!["put".into(), dst_remote.to_string(), crate::panel::remote_join(dst_dir, &name), local]);
            if mv {
                let mut rm = vec!["rm".into(), src_remote.to_string(), path.clone()];
                if *dir {
                    rm.push("dir".into());
                }
                steps.push(rm);
            }
        }
        let label = if items.len() == 1 { items[0].0.rsplit('/').next().unwrap_or("").to_string() } else { format!("{} items", items.len()) };
        let cleanup = format!("rm -rf -- {}", lvim_fuzzy_plugin::types::quote(&tmp.to_string_lossy()));
        // the temporary copy goes when it all went well (one left by a failure is under the cache's limit, which prunes it)
        self.remote_job(if mv { JobKind::Move } else { JobKind::Copy }, label, steps, Some(cleanup));
    }

    /// Delete on a remote panel: asks, then removes through the plugin (a remote has no trash).
    pub(super) fn remote_delete(&mut self) {
        let Some((remote, _)) = self.p().remote().map(|(r, p)| (r.to_string(), p.to_string())) else { return };
        let p = self.p();
        let names: Vec<String> = if p.marked.is_empty() {
            p.current().filter(|e| !e.is_parent()).map(|e| e.name.clone()).into_iter().collect()
        } else {
            p.marked.iter().cloned().collect()
        };
        let items: Vec<(String, bool)> =
            p.entries.iter().filter(|e| names.contains(&e.name)).filter_map(|e| p.remote_path_of(e).map(|rp| (rp, e.is_dir()))).collect();
        if items.is_empty() {
            return;
        }
        let what = if items.len() == 1 { items[0].0.clone() } else { format!("{} items", items.len()) };
        self.dialog = Some(Dialog::Confirm {
            title: "Delete from the remote".into(),
            lines: vec![format!("Delete {what} on {remote} for good? There is no trash there.")],
            action: ConfirmAction::RemoteRm { remote, items },
        });
    }
}
