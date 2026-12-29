//! Go catalogFormat 2 omits schemas. Never use a disk snapshot as a
//! validation schema or as proof that a transport is authenticated.
use super::*;
impl State {
    pub(super) fn cache(&self, dir: &Path) {
        let mut output = json!({});
        for (id, e) in &self.entries {
            let r = &self.file.servers[id];
            if !r.enabled || !r.config.references().is_empty() {
                continue;
            }
            let Some(c) = e.catalog() else { continue };
            let v = c.metadata();
            let tools = c
                .all
                .iter()
                .map(|s| json!({"server":id,"name":s.name,"description":s.description}))
                .collect::<Vec<_>>();
            output[id] = json!({"Format":2,"Revision":r.revision,"Data":{"Title":v["title"],
                "Version":v["version"].as_str().unwrap_or_default(),
                "Description":v["description"].as_str().unwrap_or_default(),
                "Instructions":v["instructions"].as_str().unwrap_or_default(),"Tools":tools,"Date":e.date}});
        }
        let _ = write(&dir.join("mcp-catalog.json"), &output);
    }
    pub(super) fn warm(&mut self, dir: &Path) {
        let file = dir.join("mcp-catalog.json");
        if !std::fs::symlink_metadata(&file).is_ok_and(|m| m.is_file() && m.len() <= 8 << 20) {
            return;
        }
        let Ok(data) = std::fs::read(file) else {
            return;
        };
        let Ok(cache) = decode::<Value>(&data) else {
            return;
        };
        for (id, e) in &mut self.entries {
            let rec = &self.file.servers[id];
            let entry = &cache[id];
            if !rec.enabled
                || !rec.config.references().is_empty()
                || entry["Format"] != 2
                || entry["Revision"] != rec.revision
            {
                continue;
            }
            let Some(server) = &e.server else { continue };
            if let Some(c) = Catalog::restore(server, &entry["Data"]) {
                e.date = entry["Data"]["Date"].as_str().unwrap_or_default().into();
                *server.catalog.write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(c));
            }
        }
    }
}
impl Administration {
    pub(in crate::mcp) fn discovered(&self, server: &Server) {
        if let Ok(mut s) = self.lock()
            && let Some(e) = s.entries.get_mut(&server.id)
            && e.server
                .as_ref()
                .is_some_and(|v| std::ptr::eq(v.as_ref(), server))
        {
            e.error.clear();
            e.date = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
            s.cache(&self.dir)
        }
    }
}
