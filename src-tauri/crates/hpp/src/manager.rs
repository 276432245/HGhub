use crate::{
    model::{self, Meta},
    native::Logs,
    network::Network,
    runtime::{self, Worker},
    store::{atomic_write, Store},
    wire::Transfer,
    PluginError, Result,
};
use futures_util::{stream, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Instant,
};

const MAX_ACTIVE_WORKERS: usize = 8;

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[path = "distribution.rs"]
mod distribution;
#[path = "endpoints.rs"]
mod endpoints;
#[path = "updater.rs"]
mod updater;
pub use distribution::{DocumentReader, ImportPreview, ImportReport, PluginOrigin, UpdateCheck};
pub use updater::{Subscription, UpdatePolicy, UpdateState};

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IndexEntry {
    meta: Meta,
    enabled: bool,
    source: Option<String>,
    #[serde(default)]
    origin: Option<PluginOrigin>,
    #[serde(default)]
    usable: bool,
    #[serde(default)]
    settings: BTreeMap<String, Value>,
    #[serde(default)]
    endpoint: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    code_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    methods: Option<Vec<String>>,
}
struct Installed {
    entry: IndexEntry,
    worker: Option<Worker>,
    draining: Vec<Worker>,
    network: Arc<Network>,
    store: Arc<Store>,
    logs: Logs,
    error: Option<PluginError>,
    revision: String,
    retired: bool,
    evicted_from_idle: bool,
    endpoint_checked: bool,
    last_used: Instant,
}
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginInfo {
    pub meta: Meta,
    pub enabled: bool,
    pub source: Option<String>,
    pub origin: Option<PluginOrigin>,
    pub can_restore: bool,
    pub status: String,
    pub methods: Vec<String>,
    pub error: Option<PluginError>,
    pub endpoint: Value,
    pub revision: String,
}
pub struct PluginManager {
    media_capabilities: Mutex<crate::capabilities::MediaCapabilities>,
    root: PathBuf,
    document_reader: Option<Arc<dyn DocumentReader>>,
    web_login: Option<Arc<dyn crate::web_login::WebLoginProvider>>,
    plugins: tokio::sync::RwLock<BTreeMap<String, Arc<tokio::sync::Mutex<Installed>>>>,
    mutation: tokio::sync::Mutex<()>,
    save_lock: tokio::sync::Mutex<()>,
    evict_lock: tokio::sync::Mutex<()>,
    strict: Option<bool>,
    cooldown: Arc<Mutex<HashMap<String, Instant>>>,
    distribution: distribution::Distribution,
    updater: updater::Updater,
    pub(crate) playback_gate: tokio::sync::RwLock<()>,
    pub(crate) resolver_preferences: crate::resolver_preferences::ResolverPreferences,
    pub sessions: crate::media::MediaSessions,
    pub library: crate::library::Library,
    pub downloads: crate::download::Downloads,
}
impl PluginManager {
    pub fn open(root: PathBuf) -> Result<Self> {
        Self::with_mode(root, None)
    }
    pub fn with_mode(root: PathBuf, strict: Option<bool>) -> Result<Self> {
        std::fs::create_dir_all(&root)?;
        let cooldown: Arc<Mutex<HashMap<String, Instant>>> = Default::default();
        let mut plugins = BTreeMap::new();
        let path = root.join("index.json");
        let index: Vec<IndexEntry> = if path.exists() {
            serde_json::from_slice(&std::fs::read(path)?)
                .map_err(|_| PluginError::internal("插件索引损坏，原文件已保留"))?
        } else {
            vec![]
        };
        let mut needs_save = false;
        for mut entry in index {
            let indexed = Meta::parse(serde_json::to_value(&entry.meta).unwrap())?;
            let plugin_path = root.join(&indexed.id).join("plugin.js");
            let mut error = None;
            // Always verify content integrity via SHA-256 while avoiding QuickJS startup
            // when the installed plugin source matches its recorded hash.
            match std::fs::read_to_string(&plugin_path).map_err(PluginError::from) {
                Ok(code) => {
                    let sha = sha256_hex(code.as_bytes());
                    if entry.code_sha256.as_deref() == Some(sha.as_str()) {
                        entry.meta = indexed.clone();
                    } else {
                        match runtime::inspect(&code) {
                            Ok(meta) if meta.id == indexed.id => {
                                if serde_json::to_value(&meta).unwrap()
                                    != serde_json::to_value(&indexed).unwrap()
                                {
                                    entry.usable = false;
                                }
                                if entry.code_sha256.is_some() {
                                    entry.methods = None;
                                }
                                entry.meta = meta;
                                entry.code_sha256 = Some(sha);
                                needs_save = true;
                            }
                            Ok(_) => {
                                error = Some(PluginError::invalid("插件文件与索引身份不一致"))
                            }
                            Err(e) => error = Some(e),
                        }
                    }
                }
                Err(e) => error = Some(e),
            }
            let mut installed =
                Self::installed(root.join(&indexed.id), entry, strict, cooldown.clone())?;
            installed.error = error;
            plugins.insert(indexed.id, Arc::new(tokio::sync::Mutex::new(installed)));
        }
        if needs_save && !plugins.is_empty() {
            let entries: Vec<IndexEntry> = plugins
                .values()
                .filter_map(|p| p.try_lock().ok().map(|g| g.entry.clone()))
                .collect();
            if entries.len() == plugins.len() {
                if let Ok(bytes) = serde_json::to_vec_pretty(&entries) {
                    let _ = atomic_write(&root.join("index.json"), &bytes);
                }
            }
        }
        let library = crate::library::Library::open(root.join("library.json"))?;
        let updater = updater::Updater::open(root.clone())?;
        let resolver_preferences = crate::resolver_preferences::ResolverPreferences::open(
            root.join("resolver-preferences.json"),
        )?;
        let downloads = crate::download::Downloads::new(root.join("downloads"));
        Ok(Self {
            media_capabilities: Default::default(),
            root,
            document_reader: None,
            web_login: None,
            plugins: tokio::sync::RwLock::new(plugins),
            mutation: tokio::sync::Mutex::new(()),
            save_lock: tokio::sync::Mutex::new(()),
            evict_lock: tokio::sync::Mutex::new(()),
            strict,
            cooldown,
            distribution: Default::default(),
            updater,
            playback_gate: Default::default(),
            resolver_preferences,
            sessions: Default::default(),
            library,
            downloads,
        })
    }
    pub fn with_web_login(mut self, provider: Arc<dyn crate::web_login::WebLoginProvider>) -> Self {
        self.web_login = Some(provider);
        self
    }
    pub fn with_document_reader(mut self, reader: Arc<dyn DocumentReader>) -> Self {
        self.document_reader = Some(reader);
        self
    }
    pub async fn configure_media(
        &self,
        media: crate::capabilities::MediaCapabilities,
    ) -> Result<bool> {
        media.validate()?;
        let _playback = self.playback_gate.write().await;
        let _mutation = self.mutation.lock().await;
        {
            let mut current = self.media_capabilities.lock().unwrap();
            if *current == media {
                return Ok(false);
            }
            *current = media;
        }
        // Environment is a load-time snapshot: cancel old workers and sessions;
        // the next list/call initializes using the new capabilities.
        let plugins = self
            .plugins
            .read()
            .await
            .values()
            .cloned()
            .collect::<Vec<_>>();
        for plugin in plugins {
            let mut p = plugin.lock().await;
            Self::stop_active_worker(&mut p);
            self.sessions.release_plugin(&p.entry.meta.id);
            p.revision = uuid::Uuid::new_v4().to_string();
            p.entry.methods = None;
            p.evicted_from_idle = false;
            p.error = None;
        }
        Ok(true)
    }
    fn installed(
        dir: PathBuf,
        entry: IndexEntry,
        strict: Option<bool>,
        cooldown: Arc<Mutex<HashMap<String, Instant>>>,
    ) -> Result<Installed> {
        std::fs::create_dir_all(&dir)?;
        Ok(Installed {
            network: Arc::new(Network::new(
                entry.meta.clone(),
                dir.clone(),
                strict,
                cooldown,
            )?),
            store: Arc::new(Store::open(dir.join("storage.json"))?),
            entry,
            worker: None,
            draining: Vec::new(),
            logs: Default::default(),
            error: None,
            revision: uuid::Uuid::new_v4().to_string(),
            retired: false,
            evicted_from_idle: false,
            endpoint_checked: false,
            last_used: Instant::now(),
        })
    }
    async fn save(&self) -> Result<()> {
        let _save = self.save_lock.lock().await;
        let list = self
            .plugins
            .read()
            .await
            .values()
            .cloned()
            .collect::<Vec<_>>();
        let mut entries = vec![];
        for p in list {
            entries.push(p.lock().await.entry.clone());
        }
        atomic_write(
            &self.root.join("index.json"),
            &serde_json::to_vec_pretty(&entries)
                .map_err(|_| PluginError::internal("无法保存插件索引"))?,
        )
    }
    async fn get(&self, id: &str) -> Result<Arc<tokio::sync::Mutex<Installed>>> {
        self.plugins
            .read()
            .await
            .get(id)
            .cloned()
            .ok_or_else(|| PluginError::new("NOT_FOUND", "插件未安装"))
    }
    fn settings(entry: &IndexEntry) -> Value {
        let mut v = serde_json::Map::new();
        for s in &entry.meta.settings {
            if let Some(k) = s["key"].as_str() {
                if let Some(val) = entry.settings.get(k).or_else(|| s.get("default")) {
                    v.insert(k.into(), val.clone());
                }
            }
        }
        Value::Object(v)
    }
    fn requirements(&self, meta: &Meta) -> Result<()> {
        for r in &meta.requires {
            let supported = match r.r#type.as_str() {
                "feature" if r.name == "webview" => self.web_login.is_some(),
                "api" if r.name == "webview.open" => self.web_login.is_some(),
                "feature" => r.name == "charset.legacy",
                "api" => [
                    "http.fetch",
                    "storage.get",
                    "storage.set",
                    "storage.delete",
                    "storage.clear",
                    "storage.keys",
                    "cookies.get",
                    "cookies.set",
                    "cookies.clear",
                    "html.parse",
                    "crypto.digest",
                    "crypto.hmac",
                    "crypto.aesEncrypt",
                    "crypto.aesDecrypt",
                    "crypto.rsaEncrypt",
                    "crypto.randomBytes",
                    "crypto.randomUUID",
                    "codec.base64Encode",
                    "codec.base64Decode",
                    "codec.hexEncode",
                    "codec.hexDecode",
                    "codec.utf8Encode",
                    "codec.utf8Decode",
                    "codec.decodeText",
                    "settings.get",
                    "settings.getAll",
                    "endpoint.url",
                ]
                .contains(&r.name.as_str()),
                _ => false,
            };
            if !supported {
                return Err(PluginError::new(
                    "UNSUPPORTED",
                    format!("缺少必需能力 {}:{}", r.r#type, r.name),
                ));
            }
        }
        Ok(())
    }
    fn stop_active_worker(p: &mut Installed) {
        p.draining.retain(|w| !w.exited());
        if let Some(w) = p.worker.take() {
            w.stop();
            if !w.exited() {
                p.draining.push(w);
            }
        }
    }
    async fn drain_workers(p: &mut Installed) -> Result<()> {
        p.draining.retain(|w| !w.exited());
        if let Some(w) = p.worker.take() {
            if !w.exited() {
                p.draining.push(w);
            }
        }
        while let Some(w) = p.draining.last().cloned() {
            w.stop_and_wait().await?;
            p.draining.pop();
        }
        Ok(())
    }
    async fn stop_temp_worker(p: &mut Installed, w: Worker) -> Result<()> {
        if let Err(err) = w.stop_and_wait().await {
            p.draining.retain(|d| !d.exited());
            if !w.exited() {
                p.draining.push(w);
            }
            return Err(err);
        }
        Ok(())
    }
    async fn initialize(&self, p: &mut Installed, full: bool) -> Result<Worker> {
        self.initialize_inner(p, full, full).await
    }
    async fn initialize_inner(
        &self,
        p: &mut Installed,
        full: bool,
        refresh_endpoints: bool,
    ) -> Result<Worker> {
        if p.retired {
            return Err(PluginError::cancelled());
        }
        if !p.entry.enabled {
            return Err(PluginError::new("UNSUPPORTED", "插件已停用"));
        }
        if !full {
            if let Some(w) = &p.worker {
                if let Some(error) = w.fault() {
                    p.error = Some(error.clone());
                    return Err(error);
                }
                if !w.closed() {
                    p.last_used = Instant::now();
                    return Ok(w.clone());
                }
                if p.error.is_some() {
                    return Err(p.error.clone().unwrap());
                }
            }
        }
        if full {
            self.sessions.release_plugin(&p.entry.meta.id);
            p.revision = uuid::Uuid::new_v4().to_string();
        }
        if let Err(err) = self.requirements(&p.entry.meta) {
            p.error = Some(err.clone());
            return Err(err);
        }
        Self::drain_workers(p).await?;
        let plugin_path = self.root.join(&p.entry.meta.id).join("plugin.js");
        let source = std::fs::read_to_string(&plugin_path)?;
        let sha = sha256_hex(source.as_bytes());
        if p.entry.code_sha256.as_deref() != Some(sha.as_str()) {
            let inspected = runtime::inspect(&source)?;
            if inspected.id != p.entry.meta.id {
                return Err(PluginError::invalid("插件文件与索引身份不一致"));
            }
            if serde_json::to_value(&inspected).unwrap()
                != serde_json::to_value(&p.entry.meta).unwrap()
            {
                if let Err(err) = self.requirements(&inspected) {
                    p.error = Some(err.clone());
                    return Err(err);
                }
                p.entry.meta = inspected;
                p.entry.usable = false;
                p.entry.methods = None;
                p.network = Arc::new(Network::new(
                    p.entry.meta.clone(),
                    self.root.join(&p.entry.meta.id),
                    self.strict,
                    self.cooldown.clone(),
                )?);
            }
        }
        let spawn = |p: &Installed, endpoint: Value| {
            Worker::spawn(
                source.clone(),
                p.entry.meta.clone(),
                Self::settings(&p.entry),
                endpoint,
                p.store.clone(),
                p.network.clone(),
                p.logs.clone(),
                self.media_capabilities.lock().unwrap().clone(),
                self.web_login.clone(),
            )
        };
        struct StopOnDrop(Option<Worker>);
        impl Drop for StopOnDrop {
            fn drop(&mut self) {
                if let Some(w) = self.0.take() {
                    w.stop();
                }
            }
        }
        let mut temp = StopOnDrop(Some(spawn(p, p.entry.endpoint.clone()).await?));
        let should_query_endpoints = (refresh_endpoints || p.entry.endpoint.is_null())
            && temp
                .0
                .as_ref()
                .is_some_and(|w| w.methods.contains(&"endpoints.list".into()));
        if should_query_endpoints {
            let w_ref = temp.0.as_ref().unwrap();
            let endpoints = match w_ref
                .call(
                    uuid::Uuid::new_v4().to_string(),
                    "endpoints.list".into(),
                    Transfer::from_json(json!({"refresh":false})),
                    p.entry.meta.budget("endpoints.list"),
                )
                .await
                .and_then(|result| {
                    model::validate_result(
                        "endpoints.list",
                        result.json(),
                        p.entry.meta.allow_insecure_http,
                    )
                }) {
                Ok(endpoints) => endpoints,
                Err(err) => {
                    if let Some(w) = temp.0.take() {
                        let _ = Self::stop_temp_worker(p, w).await;
                    }
                    return Err(err);
                }
            };
            let array = endpoints.as_array().unwrap();
            if array.is_empty() {
                if let Some(w) = temp.0.take() {
                    let _ = Self::stop_temp_worker(p, w).await;
                }
                return Err(PluginError::internal("线路列表为空"));
            }
            let selected = array
                .iter()
                .find(|e| e["id"] == p.entry.endpoint["id"])
                .unwrap_or(&array[0])
                .clone();
            if selected != p.entry.endpoint {
                if let Some(old_temp) = temp.0.take() {
                    Self::stop_temp_worker(p, old_temp).await?;
                }
                temp.0 = Some(spawn(p, selected.clone()).await?);
                p.entry.endpoint = selected;
            }
        }
        let w = temp.0.take().unwrap();
        if refresh_endpoints || should_query_endpoints {
            p.endpoint_checked = true;
        }
        p.entry.methods = Some(w.methods.clone());
        p.entry.code_sha256 = Some(sha);
        p.worker = Some(w.clone());
        p.evicted_from_idle = false;
        p.error = None;
        p.entry.usable = true;
        p.last_used = Instant::now();
        Ok(w)
    }
    async fn evict_idle_workers(&self, keep_id: &str) {
        let _evict_guard = self.evict_lock.lock().await;
        let all: Vec<(String, Arc<tokio::sync::Mutex<Installed>>)> = self
            .plugins
            .read()
            .await
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let mut active: Vec<(String, Instant, Arc<tokio::sync::Mutex<Installed>>)> = Vec::new();
        for (id, plugin) in all {
            if let Ok(p) = plugin.try_lock() {
                if let Some(w) = &p.worker {
                    if !w.closed() && w.fault().is_none() {
                        active.push((id, p.last_used, plugin.clone()));
                    }
                }
            }
        }
        if active.len() <= MAX_ACTIVE_WORKERS {
            return;
        }
        active.sort_by_key(|(_, last_used, _)| *last_used);
        let mut excess = active.len() - MAX_ACTIVE_WORKERS;
        for (id, _, plugin) in active {
            if excess == 0 {
                break;
            }
            if id == keep_id || self.sessions.has_active_plugin_session(&id) {
                continue;
            }
            if let Ok(mut p) = plugin.try_lock() {
                p.draining.retain(|w| !w.exited());
                let can_evict = p
                    .worker
                    .as_ref()
                    .is_some_and(|w| !w.closed() && w.fault().is_none() && w.active_calls() == 0);
                if can_evict && !self.sessions.has_active_plugin_session(&id) {
                    if let Some(w) = p.worker.take() {
                        w.stop();
                        if !w.exited() {
                            p.draining.push(w);
                        }
                        p.evicted_from_idle = true;
                    }
                    excess -= 1;
                }
            }
        }
    }
    fn info_for(&self, p: &Installed) -> PluginInfo {
        let mut info = Self::info(p);
        if p.entry.enabled && info.error.is_none() {
            if let Err(err) = self.requirements(&p.entry.meta) {
                info.status = "incompatible".into();
                info.error = Some(err);
            }
        }
        info
    }
    fn info(p: &Installed) -> PluginInfo {
        let error = p
            .error
            .clone()
            .or_else(|| p.worker.as_ref().and_then(Worker::fault));
        let methods = p
            .worker
            .as_ref()
            .map(|w| w.methods.clone())
            .unwrap_or_else(|| p.entry.methods.clone().unwrap_or_default());
        let status = if !p.entry.enabled {
            "disabled"
        } else if error.as_ref().is_some_and(|e| e.code == "UNSUPPORTED") {
            "incompatible"
        } else if error.is_some() {
            "failed"
        } else if p.worker.as_ref().is_some_and(|w| !w.closed()) {
            "ready"
        } else {
            "unloaded"
        };
        PluginInfo {
            meta: p.entry.meta.clone(),
            enabled: p.entry.enabled,
            source: p.entry.source.clone(),
            origin: p.entry.origin.clone(),
            can_restore: false,
            status: status.into(),
            methods,
            error,
            endpoint: p.entry.endpoint.clone(),
            revision: p.revision.clone(),
        }
    }
    pub async fn list(&self) -> Vec<PluginInfo> {
        let all = self
            .plugins
            .read()
            .await
            .values()
            .cloned()
            .collect::<Vec<_>>();
        // One-time lightweight methods discovery (zero network, zero live workers)
        // for legacy index.json entries that predate persisted method caching.
        let media = self.media_capabilities.lock().unwrap().clone();
        let web_login = self.web_login.is_some();
        let mut pending_discovery = Vec::new();
        for p in &all {
            let guard = p.lock().await;
            if guard.entry.enabled
                && guard.entry.methods.is_none()
                && guard.worker.is_none()
                && guard.error.is_none()
            {
                let req_err = self.requirements(&guard.entry.meta).err();
                pending_discovery.push((
                    p.clone(),
                    guard.entry.meta.id.clone(),
                    guard.revision.clone(),
                    Self::settings(&guard.entry),
                    guard.entry.endpoint.clone(),
                    guard.entry.code_sha256.clone(),
                    req_err,
                ));
            }
        }
        if !pending_discovery.is_empty() {
            let root = self.root.clone();
            let discovered: Vec<_> = stream::iter(pending_discovery.into_iter().map(
                |(plugin, id, snap_rev, snap_settings, snap_endpoint, snap_sha, req_err)| {
                    let root = root.clone();
                    let media = media.clone();
                    let settings = snap_settings.clone();
                    let endpoint = snap_endpoint.clone();
                    async move {
                        if let Some(err) = req_err {
                            return (
                                plugin,
                                snap_rev,
                                snap_settings,
                                snap_endpoint,
                                snap_sha,
                                Err(err),
                                None,
                            );
                        }
                        let path = root.join(&id).join("plugin.js");
                        let expected_id = id.clone();
                        let res = tokio::task::spawn_blocking(move || {
                            let code = std::fs::read_to_string(&path)?;
                            let sha = sha256_hex(code.as_bytes());
                            let (inspected_meta, methods) = runtime::inspect_with_methods(
                                &code,
                                &settings,
                                &endpoint,
                                &media,
                                web_login,
                            )?;
                            if inspected_meta.id != expected_id {
                                return Err(PluginError::invalid("插件文件与索引身份不一致"));
                            }
                            Ok::<_, PluginError>((inspected_meta, methods, sha))
                        })
                        .await
                        .unwrap_or_else(|_| Err(PluginError::internal("插件能力扫描失败")));
                        match res {
                            Ok((inspected_meta, methods, sha)) => (
                                plugin,
                                snap_rev,
                                snap_settings,
                                snap_endpoint,
                                snap_sha,
                                Ok((inspected_meta, methods)),
                                Some(sha),
                            ),
                            Err(err) => (
                                plugin,
                                snap_rev,
                                snap_settings,
                                snap_endpoint,
                                snap_sha,
                                Err(err),
                                None,
                            ),
                        }
                    }
                },
            ))
            .buffer_unordered(8)
            .collect()
            .await;
            let media_unchanged = *self.media_capabilities.lock().unwrap() == media;
            let mut updated = false;
            if media_unchanged {
                for (plugin, snap_rev, snap_settings, snap_endpoint, snap_sha, result, sha) in
                    discovered
                {
                    let mut p = plugin.lock().await;
                    let still_current = p.entry.enabled
                        && p.worker.is_none()
                        && p.error.is_none()
                        && p.entry.methods.is_none()
                        && p.revision == snap_rev
                        && Self::settings(&p.entry) == snap_settings
                        && p.entry.endpoint == snap_endpoint
                        && p.entry.code_sha256 == snap_sha;
                    if !still_current {
                        continue;
                    }
                    match result {
                        Ok((inspected_meta, methods)) => {
                            let Some(sha) = sha else {
                                continue;
                            };
                            if snap_sha.as_deref().is_some_and(|expected| expected != sha.as_str())
                            {
                                continue;
                            }
                            if serde_json::to_value(&inspected_meta).ok()
                                != serde_json::to_value(&p.entry.meta).ok()
                            {
                                continue;
                            }
                            let current_path = self.root.join(&p.entry.meta.id).join("plugin.js");
                            let current_sha =
                                std::fs::read(&current_path).ok().map(|b| sha256_hex(&b));
                            if current_sha.as_deref() != Some(sha.as_str()) {
                                continue;
                            }
                            p.entry.methods = Some(methods);
                            p.entry.code_sha256 = Some(sha);
                            updated = true;
                        }
                        Err(err) => {
                            p.error = Some(err);
                        }
                    }
                }
            }
            if updated {
                let _ = self.save().await;
            }
        }
        let mut out = Vec::with_capacity(all.len());
        for p in all {
            let p = p.lock().await;
            let mut info = self.info_for(&p);
            info.can_restore = self
                .root
                .join(&p.entry.meta.id)
                .join("plugin.previous.json")
                .exists();
            out.push(info);
        }
        out
    }
    pub async fn initialize_enabled(&self) {
        let _mutation = self.mutation.lock().await;
        let plugins = self
            .plugins
            .read()
            .await
            .values()
            .cloned()
            .collect::<Vec<_>>();
        for plugin in plugins {
            let spawned_id = {
                let mut p = plugin.lock().await;
                if p.entry.enabled && p.worker.is_none() && p.error.is_none() {
                    let id = p.entry.meta.id.clone();
                    if let Err(error) = self.initialize(&mut p, true).await {
                        p.error = Some(error);
                        None
                    } else {
                        Some(id)
                    }
                } else {
                    None
                }
            };
            if let Some(id) = spawned_id {
                self.evict_idle_workers(&id).await;
            }
        }
        let _ = self.save().await;
    }
    pub async fn import_code(
        &self,
        code: String,
        source: Option<String>,
        allow_downgrade: bool,
    ) -> Result<PluginInfo> {
        self.import_code_mode(code, source, allow_downgrade, false)
            .await
    }
    pub async fn import_code_mode(
        &self,
        code: String,
        source: Option<String>,
        allow_downgrade: bool,
        install_only: bool,
    ) -> Result<PluginInfo> {
        self.install_code(
            code,
            source,
            None,
            allow_downgrade,
            Some(!install_only),
            None,
            false,
            None,
        )
        .await
    }
    async fn install_code(
        &self,
        code: String,
        source: Option<String>,
        origin: Option<PluginOrigin>,
        allow_downgrade: bool,
        enabled: Option<bool>,
        expected_revision: Option<&str>,
        restoring: bool,
        cancel: Option<&tokio_util::sync::CancellationToken>,
    ) -> Result<PluginInfo> {
        let cancel = cancel.cloned().unwrap_or_default();
        let _mutation = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(PluginError::cancelled()),
            guard = self.mutation.lock() => guard,
        };
        let copy = code.clone();
        let meta = tokio::task::spawn_blocking(move || runtime::inspect(&copy))
            .await
            .map_err(|_| PluginError::internal("插件检查失败"))??;
        if cancel.is_cancelled() {
            return Err(PluginError::cancelled());
        }
        let existing = self.plugins.read().await.get(&meta.id).cloned();
        let mut settings = BTreeMap::new();
        let mut endpoint = Value::Null;
        let mut was_enabled = true;
        let mut previous = None;
        if let Some(p) = &existing {
            let p = p.lock().await;
            if expected_revision.is_some_and(|r| r != p.revision) {
                return Err(PluginError::invalid("插件已变化，请重新检查更新"));
            }
            if model::version(&meta.version)? < model::version(&p.entry.meta.version)?
                && !allow_downgrade
            {
                return Err(PluginError::invalid("该版本更低；确认降级后再导入"));
            }
            settings = p.entry.settings.clone();
            endpoint = p.entry.endpoint.clone();
            was_enabled = p.entry.enabled;
            if !restoring && p.entry.usable {
                previous = Some(distribution::Snapshot {
                    code: std::fs::read_to_string(self.root.join(&meta.id).join("plugin.js"))?,
                    entry: p.entry.clone(),
                });
            }
        } else if expected_revision.is_some() {
            return Err(PluginError::invalid("插件已移除，请重新导入"));
        }
        if restoring {
            let snapshot: distribution::Snapshot = serde_json::from_slice(&std::fs::read(
                self.root.join(&meta.id).join("plugin.previous.json"),
            )?)
            .map_err(|_| PluginError::invalid("恢复文件损坏"))?;
            let current = settings;
            settings = snapshot.entry.settings;
            settings.extend(current);
        }
        settings.retain(|key, value| {
            meta.settings
                .iter()
                .find(|s| s["key"].as_str() == Some(key))
                .is_some_and(|s| model::validate_setting(s, value).is_ok())
        });
        if cancel.is_cancelled() {
            return Err(PluginError::cancelled());
        }
        let dir = self.root.join(&meta.id);
        std::fs::create_dir_all(&dir)?;
        let file = dir.join("plugin.js");
        if let Some(previous) = previous {
            atomic_write(
                &dir.join("plugin.previous.json"),
                &serde_json::to_vec(&previous)
                    .map_err(|_| PluginError::internal("无法保存恢复文件"))?,
            )?;
        }
        // Keep stale references from reinitializing against a replaced file. Wait for the old
        // thread to finish before reopening storage/cookies, so final writes are visible.
        let old_code = std::fs::read(&file).ok();
        let entry = IndexEntry {
            meta: meta.clone(),
            enabled: enabled.unwrap_or(was_enabled),
            source,
            origin,
            usable: false,
            settings,
            endpoint,
            code_sha256: Some(sha256_hex(code.as_bytes())),
            methods: None,
        };
        let mut old_guard = match &existing {
            Some(old) => Some(old.lock().await),
            None => None,
        };
        if let Some(old) = old_guard.as_mut() {
            Self::drain_workers(old).await?;
        }
        let mut p = Self::installed(dir.clone(), entry, self.strict, self.cooldown.clone())?;
        if let Some(old) = old_guard.as_ref() {
            p.store = old.store.clone();
        }
        if cancel.is_cancelled() {
            return Err(PluginError::cancelled());
        }
        atomic_write(&file, code.as_bytes())?;
        if let Some(old) = old_guard.as_mut() {
            old.retired = true;
        }
        drop(old_guard);
        self.sessions.release_plugin(&meta.id);
        if p.entry.enabled {
            if let Err(e) = self.initialize(&mut p, true).await {
                p.error = Some(e);
            }
        }
        let mut info = self.info_for(&p);
        info.can_restore = dir.join("plugin.previous.json").exists();
        let spawned = p.worker.is_some();
        self.plugins
            .write()
            .await
            .insert(meta.id.clone(), Arc::new(tokio::sync::Mutex::new(p)));
        if let Err(e) = self.save().await {
            let mut leftover = Vec::new();
            if let Some(new) = self.plugins.write().await.remove(&meta.id) {
                let mut new_guard = new.lock().await;
                if Self::drain_workers(&mut new_guard).await.is_err() {
                    leftover.extend(new_guard.draining.drain(..));
                }
            }
            if let Some(bytes) = old_code {
                atomic_write(&file, &bytes)?;
            } else {
                let _ = std::fs::remove_file(&file);
            }
            if let Some(old) = existing {
                let mut old_guard = old.lock().await;
                old_guard.retired = false;
                old_guard.draining.extend(leftover);
                drop(old_guard);
                self.plugins.write().await.insert(meta.id, old);
            }
            return Err(e);
        }
        if spawned {
            self.evict_idle_workers(&meta.id).await;
        }
        Ok(info)
    }
    pub async fn retry(&self, id: &str) -> Result<PluginInfo> {
        let _mutation = self.mutation.lock().await;
        let p = self.get(id).await?;
        let (info, spawned) = {
            let mut p = p.lock().await;
            if let Err(e) = self.initialize(&mut p, true).await {
                p.error = Some(e);
            }
            (self.info_for(&p), p.worker.is_some())
        };
        if spawned {
            self.evict_idle_workers(id).await;
        }
        self.save().await?;
        Ok(info)
    }
    pub async fn set_enabled(&self, id: &str, enabled: bool) -> Result<PluginInfo> {
        let _mutation = self.mutation.lock().await;
        let p = self.get(id).await?;
        let (info, spawned) = {
            let mut p = p.lock().await;
            p.entry.enabled = enabled;
            Self::stop_active_worker(&mut p);
            self.sessions.release_plugin(id);
            p.error = None;
            if enabled {
                if let Err(e) = self.initialize(&mut p, true).await {
                    p.error = Some(e);
                }
            }
            (self.info_for(&p), p.worker.is_some())
        };
        if spawned {
            self.evict_idle_workers(id).await;
        }
        self.save().await?;
        Ok(info)
    }
    pub async fn remove(&self, id: &str) -> Result<()> {
        let _mutation = self.mutation.lock().await;
        let p = self.get(id).await?;
        {
            let mut p = p.lock().await;
            Self::drain_workers(&mut p).await?;
            self.sessions.release_plugin(id);
        }
        self.plugins.write().await.remove(id);
        self.save().await?;
        // The ID was validated on import/load; resolved target must remain an immediate child.
        let target = self.root.join(id).canonicalize()?;
        let root = self.root.canonicalize()?;
        if target.parent() != Some(root.as_path()) {
            return Err(PluginError::invalid("插件目录越界"));
        }
        std::fs::remove_dir_all(target)?;
        Ok(())
    }
    pub async fn call_transfer(
        &self,
        id: &str,
        method: &str,
        params: Transfer,
        request_id: String,
    ) -> Result<Transfer> {
        self.call_scoped(id, method, params, request_id, false).await
    }
    pub(crate) async fn call_scoped(
        &self,
        id: &str,
        method: &str,
        mut params: Transfer,
        request_id: String,
        user_auth: bool,
    ) -> Result<Transfer> {
        if request_id.is_empty() || request_id.len() > 128 {
            return Err(PluginError::invalid("requestId 无效"));
        }
        crate::forms::validate_params(method, &params.json())?;
        let plugin = self.get(id).await?;
        let (w, _call_lease, meta, logs, spawned_new) = {
            let mut p = plugin.lock().await;
            let was_unloaded = p.worker.as_ref().is_none_or(Worker::closed);
            let full = p.worker.is_none() && !p.evicted_from_idle && p.endpoint_checked;
            let refresh_endpoints = p.entry.endpoint.is_null() || !p.endpoint_checked;
            let w = self.initialize_inner(&mut p, full, refresh_endpoints).await?;
            if !w.methods.iter().any(|m| m == method) {
                return Err(PluginError::new("UNSUPPORTED", "插件未实现该方法"));
            }
            if matches!(
                method,
                "media.resolvePlayback" | "live.resolve" | "resolver.resolve"
            ) {
                let Transfer::Object(ref mut fields) = params else {
                    return Err(PluginError::invalid("播放参数必须是对象"));
                };
                fields.insert("codecs".into(), Transfer::from_json(json!(w.media.codecs)));
            }
            let lease = w
                .acquire_call_lease()
                .ok_or_else(|| PluginError::new("RATE_LIMITED", "插件调用不可用"))?;
            (w, lease, p.entry.meta.clone(), p.logs.clone(), was_unloaded)
        };
        if spawned_new {
            self.evict_idle_workers(id).await;
        }
        let result = w
            .call_scoped(
                request_id.clone(),
                method.into(),
                params,
                meta.budget(method),
                user_auth && method == "auth.submit",
            )
            .await
            .map_err(|mut e| {
                if matches!(e.code.as_str(), "AUTH_REQUIRED" | "AUTH_EXPIRED") {
                    e.plugin_id = Some(id.into());
                }
                e
            })?;
        if method == "transformResource" {
            result.validate(8 * 1024 * 1024)?;
            return Ok(result);
        }
        let mut warnings = Vec::new();
        let validated = model::validate_result_with_warnings(
            method,
            result.json(),
            meta.allow_insecure_http,
            &mut warnings,
        );
        for warning in warnings {
            crate::native::validation_log(&logs, "warn", &warning, &request_id);
        }
        if let Err(e) = &validated {
            crate::native::validation_log(&logs, "error", &e.message, &request_id);
        }
        validated.map(Transfer::from_json)
    }
    pub async fn call(
        &self,
        id: &str,
        method: &str,
        params: Value,
        request_id: String,
    ) -> Result<Value> {
        self.call_transfer(id, method, Transfer::from_json(params), request_id)
            .await
            .map(|v| v.json())
    }
    pub async fn cancel(&self, request_id: &str) {
        self.sessions.cancel_refresh_waiter(request_id);
        self.distribution.cancel(request_id);
        let list = self
            .plugins
            .read()
            .await
            .values()
            .cloned()
            .collect::<Vec<_>>();
        for p in list {
            if let Some(w) = &p.lock().await.worker {
                w.cancel(request_id);
            }
        }
    }
    pub async fn logs(&self, id: &str) -> Result<Vec<Value>> {
        let p = self.get(id).await?;
        let p = p.lock().await;
        let logs = p.logs.lock().unwrap().snapshot();
        Ok(logs)
    }
    pub async fn settings_get(&self, id: &str) -> Result<Value> {
        Ok(Self::settings(&self.get(id).await?.lock().await.entry))
    }
    pub async fn settings_set(&self, id: &str, key: String, value: Value) -> Result<PluginInfo> {
        let _mutation = self.mutation.lock().await;
        let plugin = self.get(id).await?;
        let (info, spawned) = {
            let mut p = plugin.lock().await;
            let s = p
                .entry
                .meta
                .settings
                .iter()
                .find(|s| s["key"] == key)
                .ok_or_else(|| PluginError::invalid("未知设置 key"))?;
            model::validate_setting(s, &value)?;
            p.entry.settings.insert(key, value);
            p.entry.methods = None;
            self.sessions.release_plugin(id);
            Self::stop_active_worker(&mut p);
            if let Err(e) = self.initialize(&mut p, true).await {
                p.error = Some(e);
            }
            (self.info_for(&p), p.worker.is_some())
        };
        if spawned {
            self.evict_idle_workers(id).await;
        }
        self.save().await?;
        Ok(info)
    }
    pub async fn endpoint_set(&self, id: &str, endpoint_id: &str) -> Result<PluginInfo> {
        let entries = self
            .call(
                id,
                "endpoints.list",
                json!({"refresh":false}),
                uuid::Uuid::new_v4().to_string(),
            )
            .await?;
        let selected = entries
            .as_array()
            .and_then(|a| a.iter().find(|e| e["id"] == endpoint_id))
            .ok_or_else(|| PluginError::invalid("线路 ID 不存在"))?
            .clone();
        let _mutation = self.mutation.lock().await;
        let plugin = self.get(id).await?;
        let (info, spawned) = {
            let mut p = plugin.lock().await;
            p.entry.endpoint = selected;
            p.entry.methods = None;
            p.revision = uuid::Uuid::new_v4().to_string();
            self.sessions.release_plugin(id);
            Self::stop_active_worker(&mut p);
            if let Err(e) = self.initialize(&mut p, false).await {
                p.error = Some(e);
            }
            (self.info_for(&p), p.worker.is_some())
        };
        if spawned {
            self.evict_idle_workers(id).await;
        }
        self.save().await?;
        Ok(info)
    }
    pub(crate) async fn network(&self, id: &str) -> Result<Arc<Network>> {
        let p = self.get(id).await?;
        let p = p.lock().await;
        if !p.entry.enabled {
            return Err(PluginError::new("UNSUPPORTED", "插件已停用"));
        }
        Ok(p.network.clone())
    }
    pub async fn meta(&self, id: &str) -> Result<Meta> {
        Ok(self.get(id).await?.lock().await.entry.meta.clone())
    }
    pub(crate) async fn revision(&self, id: &str) -> Result<String> {
        let p = self.get(id).await?;
        let p = p.lock().await;
        if !p.entry.enabled {
            return Err(PluginError::cancelled());
        }
        Ok(p.revision.clone())
    }
}
impl Drop for PluginManager {
    fn drop(&mut self) {
        if let Ok(all) = self.plugins.try_read() {
            for p in all.values() {
                if let Ok(p) = p.try_lock() {
                    if let Some(w) = &p.worker {
                        w.stop();
                    }
                    for w in &p.draining {
                        w.stop();
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod lazy_boot_tests {
    use super::*;

    fn sample_plugin(id: &str, version: &str) -> String {
        format!(
            r#"export const meta={{id:"{id}",name:"P {id}",version:"{version}",protocol:1}};
export default hg=>({{
  media:{{getDetail({{id}}){{return {{id,title:"{version}",playlists:[{{id:"main",episodes:[]}}]}};}},resolvePlayback(){{return {{streams:[{{url:"https://fixture.invalid/a.mp4",format:"progressive"}}]}};}}}},
  search:{{search({{query}}){{return {{items:[{{id:"1",title:query}}]}};}}}}
}});"#
        )
    }

    #[tokio::test]
    async fn lazy_list_preserves_methods_without_spawning_and_reinspects_on_change() {
        let dir = tempfile::tempdir().unwrap();
        let manager = PluginManager::open(dir.path().into()).unwrap();
        manager
            .import_code(sample_plugin("fixture.lazy", "1.0.0"), None, false)
            .await
            .unwrap();
        drop(manager);

        // Reopen: list() must NOT spawn a worker yet must expose cached methods.
        let reopened = PluginManager::open(dir.path().into()).unwrap();
        let listed = reopened.list().await;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].status, "unloaded");
        assert!(listed[0].methods.contains(&"search.search".to_string()));
        assert!(listed[0].methods.contains(&"media.resolvePlayback".to_string()));

        // Calling lazily activates the worker to "ready".
        let res = reopened
            .call(
                "fixture.lazy",
                "search.search",
                json!({"query":"hi"}),
                "req-1".into(),
            )
            .await
            .unwrap();
        assert_eq!(res["items"][0]["title"], "hi");
        assert_eq!(reopened.list().await[0].status, "ready");
        drop(reopened);

        // Mutate plugin.js on disk: fingerprint mismatch must trigger re-inspect on reopen.
        std::fs::write(
            dir.path().join("fixture.lazy").join("plugin.js"),
            sample_plugin("fixture.lazy", "2.0.0"),
        )
        .unwrap();
        let updated = PluginManager::open(dir.path().into()).unwrap();
        let listed = updated.list().await;
        assert_eq!(listed[0].meta.version, "2.0.0");
        assert!(listed[0].methods.contains(&"search.search".to_string()));
    }

    #[tokio::test]
    async fn bounded_worker_pool_caps_concurrent_live_workers() {
        let dir = tempfile::tempdir().unwrap();
        let manager = PluginManager::open(dir.path().into()).unwrap();
        for i in 0..10 {
            let id = format!("fixture.pool{i}");
            manager
                .import_code(sample_plugin(&id, "1.0.0"), None, false)
                .await
                .unwrap();
        }
        drop(manager);

        let reopened = PluginManager::open(dir.path().into()).unwrap();
        for i in 0..10 {
            let id = format!("fixture.pool{i}");
            let res = reopened
                .call(&id, "search.search", json!({"query":"ok"}), format!("r-{i}"))
                .await
                .unwrap();
            assert_eq!(res["items"][0]["title"], "ok");
        }
        let ready_count = reopened
            .list()
            .await
            .into_iter()
            .filter(|p| p.status == "ready")
            .count();
        assert!(
            ready_count <= MAX_ACTIVE_WORKERS,
            "expected <= {MAX_ACTIVE_WORKERS} live workers, got {ready_count}"
        );
    }

    #[tokio::test]
    async fn initialize_enabled_respects_worker_cap_and_cached_methods_check_requirements() {
        let dir = tempfile::tempdir().unwrap();
        let manager = PluginManager::open(dir.path().into()).unwrap();
        for i in 0..10 {
            let id = format!("fixture.init{i}");
            manager
                .import_code(sample_plugin(&id, "1.0.0"), None, false)
                .await
                .unwrap();
        }
        // Import a plugin requiring webview without a provider -> incompatible.
        let web_req = r#"export const meta={id:"fixture.web",name:"Web",version:"1.0.0",protocol:1,requires:[{type:"feature",name:"webview"}]};
export default ()=>({media:{getDetail(){},resolvePlayback(){}}});"#;
        let info = manager
            .import_code(web_req.into(), None, false)
            .await
            .unwrap();
        assert_eq!(info.status, "incompatible");
        drop(manager);

        let reopened = PluginManager::open(dir.path().into()).unwrap();
        // Verify cached-methods list() checks requirements() even BEFORE initialize_enabled().
        let pre_init = reopened.list().await;
        let web_pre = pre_init.iter().find(|p| p.meta.id == "fixture.web").unwrap();
        assert_eq!(web_pre.status, "incompatible");

        reopened.initialize_enabled().await;
        let list = reopened.list().await;
        let ready_count = list.iter().filter(|p| p.status == "ready").count();
        assert!(
            ready_count <= MAX_ACTIVE_WORKERS,
            "initialize_enabled must cap live workers to {MAX_ACTIVE_WORKERS}, got {ready_count}"
        );
        let web_info = list.iter().find(|p| p.meta.id == "fixture.web").unwrap();
        assert_eq!(web_info.status, "incompatible");
    }

    #[tokio::test]
    async fn out_of_band_identity_drift_is_rejected_on_activation() {
        let dir = tempfile::tempdir().unwrap();
        let manager = PluginManager::open(dir.path().into()).unwrap();
        manager
            .import_code(sample_plugin("fixture.drift", "1.0.0"), None, false)
            .await
            .unwrap();
        drop(manager);

        let reopened = PluginManager::open(dir.path().into()).unwrap();
        // Tamper plugin.js out-of-band after open() with a mismatched meta.id.
        std::fs::write(
            dir.path().join("fixture.drift").join("plugin.js"),
            sample_plugin("fixture.hijacked", "9.9.9"),
        )
        .unwrap();
        let err = reopened
            .call(
                "fixture.drift",
                "search.search",
                json!({"query":"x"}),
                "req-drift".into(),
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, "INVALID_ARGUMENT");
    }

    #[tokio::test]
    async fn concurrent_activations_respect_worker_cap() {
        let dir = tempfile::tempdir().unwrap();
        let manager = PluginManager::open(dir.path().into()).unwrap();
        for i in 0..10 {
            let id = format!("fixture.conc{i}");
            manager
                .import_code(sample_plugin(&id, "1.0.0"), None, false)
                .await
                .unwrap();
        }
        drop(manager);

        let reopened = Arc::new(PluginManager::open(dir.path().into()).unwrap());
        let mut tasks = Vec::new();
        for i in 0..10 {
            let mgr = reopened.clone();
            tasks.push(tokio::spawn(async move {
                let id = format!("fixture.conc{i}");
                mgr.call(&id, "search.search", json!({"query":"ok"}), format!("c-{i}"))
                    .await
                    .unwrap()
            }));
        }
        for t in tasks {
            t.await.unwrap();
        }
        let ready_count = reopened
            .list()
            .await
            .into_iter()
            .filter(|p| p.status == "ready")
            .count();
        assert!(
            ready_count <= MAX_ACTIVE_WORKERS,
            "concurrent activations must cap live workers to {MAX_ACTIVE_WORKERS}, got {ready_count}"
        );
    }
}
