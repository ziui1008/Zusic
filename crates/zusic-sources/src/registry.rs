//! Built-in source adapter registry and secondary-developer extension hook.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use zusic_core::{AppError, ErrorCode};

use crate::base::{SourceAdapter, SourceMetadata};
use crate::bilibili::BilibiliAdapter;
use crate::kugou::KugouAdapter;
use crate::kuwo::KuwoAdapter;
use crate::migu::MiguAdapter;
use crate::netease::NeteaseAdapter;
use crate::qianqian::QianqianAdapter;
use crate::qq::QQAdapter;
use crate::ximalaya::XimalayaAdapter;

pub struct BuiltinAdapterSpec {
    pub source_id: &'static str,
    pub display_name: &'static str,
    pub supports_playlist: bool,
    pub supports_episodes: bool,
}

pub const BUILTIN_ADAPTER_SPECS: &[BuiltinAdapterSpec] = &[
    BuiltinAdapterSpec {
        source_id: "NeteaseMusicClient",
        display_name: "NetEase Cloud Music",
        supports_playlist: true,
        supports_episodes: false,
    },
    BuiltinAdapterSpec {
        source_id: "QQMusicClient",
        display_name: "QQ Music",
        supports_playlist: true,
        supports_episodes: false,
    },
    BuiltinAdapterSpec {
        source_id: "KugouMusicClient",
        display_name: "Kugou Music",
        supports_playlist: true,
        supports_episodes: false,
    },
    BuiltinAdapterSpec {
        source_id: "KuwoMusicClient",
        display_name: "Kuwo Music",
        supports_playlist: true,
        supports_episodes: false,
    },
    BuiltinAdapterSpec {
        source_id: "MiguMusicClient",
        display_name: "Migu Music",
        supports_playlist: true,
        supports_episodes: false,
    },
    BuiltinAdapterSpec {
        source_id: "QianqianMusicClient",
        display_name: "Qianqian Music",
        supports_playlist: true,
        supports_episodes: false,
    },
    BuiltinAdapterSpec {
        source_id: "BilibiliMusicClient",
        display_name: "Bilibili",
        supports_playlist: false,
        supports_episodes: false,
    },
    BuiltinAdapterSpec {
        source_id: "XimalayaMusicClient",
        display_name: "Ximalaya",
        supports_playlist: false,
        supports_episodes: true,
    },
];

pub const MAINSTREAM_FIVE_IDS: &[&str] = &[
    "NeteaseMusicClient",
    "QQMusicClient",
    "KugouMusicClient",
    "KuwoMusicClient",
    "MiguMusicClient",
];

pub trait SourceAdapterFactory: Send + Sync {
    fn metadata(&self) -> &SourceMetadata;
    fn create(&self) -> Arc<dyn SourceAdapter>;
}

struct ClosureFactory<F>
where
    F: Fn() -> Arc<dyn SourceAdapter> + Send + Sync,
{
    metadata: SourceMetadata,
    ctor: F,
}

impl<F> SourceAdapterFactory for ClosureFactory<F>
where
    F: Fn() -> Arc<dyn SourceAdapter> + Send + Sync,
{
    fn metadata(&self) -> &SourceMetadata {
        &self.metadata
    }

    fn create(&self) -> Arc<dyn SourceAdapter> {
        (self.ctor)()
    }
}

pub fn make_factory<F>(metadata: SourceMetadata, ctor: F) -> Arc<dyn SourceAdapterFactory>
where
    F: Fn() -> Arc<dyn SourceAdapter> + Send + Sync + 'static,
{
    Arc::new(ClosureFactory { metadata, ctor })
}

struct RegistryState {
    order: Vec<String>,
    entries: BTreeMap<String, Arc<dyn SourceAdapterFactory>>,
}

pub struct SourceRegistry {
    state: RwLock<RegistryState>,
}

impl Default for SourceRegistry {
    fn default() -> Self {
        Self::new(true)
    }
}

impl SourceRegistry {
    pub fn new(auto_register_builtins: bool) -> Self {
        let reg = Self {
            state: RwLock::new(RegistryState {
                order: Vec::new(),
                entries: BTreeMap::new(),
            }),
        };
        if auto_register_builtins {
            reg.register_builtin_defaults();
        }
        reg
    }

    pub fn register_builtin_defaults(&self) {
        let built: Vec<Arc<dyn SourceAdapter>> = vec![
            Arc::new(NeteaseAdapter::new()),
            Arc::new(QQAdapter::new(false)),
            Arc::new(KugouAdapter::new()),
            Arc::new(KuwoAdapter::new()),
            Arc::new(MiguAdapter::new()),
            Arc::new(QianqianAdapter::new()),
            Arc::new(BilibiliAdapter::new()),
            Arc::new(XimalayaAdapter::new(None)),
        ];
        for spec in BUILTIN_ADAPTER_SPECS {
            let sid = spec.source_id;
            let adapter = built
                .iter()
                .find(|a| a.metadata().source_id == sid)
                .expect("builtin spec must match adapter")
                .clone();
            let meta = adapter.metadata().clone();
            let factory: Arc<dyn SourceAdapterFactory> = match sid {
                "NeteaseMusicClient" => make_factory(meta, || Arc::new(NeteaseAdapter::new())),
                "QQMusicClient" => make_factory(meta, || Arc::new(QQAdapter::new(false))),
                "KugouMusicClient" => make_factory(meta, || Arc::new(KugouAdapter::new())),
                "KuwoMusicClient" => make_factory(meta, || Arc::new(KuwoAdapter::new())),
                "MiguMusicClient" => make_factory(meta, || Arc::new(MiguAdapter::new())),
                "QianqianMusicClient" => make_factory(meta, || Arc::new(QianqianAdapter::new())),
                "BilibiliMusicClient" => make_factory(meta, || Arc::new(BilibiliAdapter::new())),
                "XimalayaMusicClient" => {
                    make_factory(meta, || Arc::new(XimalayaAdapter::new(None)))
                }
                _ => unreachable!(),
            };
            let _ = self.register(factory);
        }
    }

    pub fn register(&self, factory: Arc<dyn SourceAdapterFactory>) -> Result<String, AppError> {
        let sid = factory.metadata().source_id.trim().to_string();
        if sid.is_empty() {
            return Err(AppError::new(
                ErrorCode::InvalidInput,
                "SourceMetadata.source_id must not be empty.",
            ));
        }
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
        if !guard.entries.contains_key(&sid) {
            guard.order.push(sid.clone());
        }
        guard.entries.insert(sid.clone(), factory);
        Ok(sid)
    }

    pub fn unregister(&self, source_id: &str) -> bool {
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
        guard.order.retain(|id| id != source_id);
        guard.entries.remove(source_id).is_some()
    }

    pub fn get(&self, source_id: &str) -> Option<Arc<dyn SourceAdapterFactory>> {
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
        guard.entries.get(source_id).cloned()
    }

    pub fn create(&self, source_id: &str) -> Result<Arc<dyn SourceAdapter>, AppError> {
        let factory = {
            let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
            guard.entries.get(source_id).cloned()
        };
        match factory {
            Some(f) => Ok(f.create()),
            None => Err(AppError::with_source(
                ErrorCode::InvalidInput,
                format!("Unknown or unregistered source_id: '{source_id}'"),
                Some(source_id),
            )),
        }
    }

    pub fn list_metadata(&self) -> Vec<SourceMetadata> {
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
        guard
            .order
            .iter()
            .filter_map(|id| guard.entries.get(id).map(|f| f.metadata().clone()))
            .collect()
    }

    pub fn available_source_ids(&self) -> Vec<String> {
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
        guard.order.clone()
    }

    pub fn contains(&self, source_id: &str) -> bool {
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
        guard.entries.contains_key(source_id)
    }
}
