//! Engine initialization (model loading, dictionary setup)

use std::sync::mpsc;

use anyhow::{Context, Result};
use karukan_engine::ModelSource;
use tracing::debug;

use crate::config::settings::{RerankMode, StrategyMode};

use super::*;

/// Process-global cache of the merged user dictionary, keyed by what the
/// directory held when it was read (`DirStamp`).
///
/// The merged dictionary (potentially several large TSVs) takes seconds to
/// load and merge. Karukan creates one engine per input context; without
/// this cache, every new context (window/field switch) re-read and
/// re-merged all dictionaries. Keyed rather than set once, so a word
/// registered while the server runs is read in place: the first engine to
/// see the directory change reloads it, the others find it cached.
static USER_DICT_CACHE: std::sync::Mutex<Option<(DirStamp, Option<std::sync::Arc<Dictionary>>)>> =
    std::sync::Mutex::new(None);

/// How often an engine looks at the user dictionary directory for changes.
const USER_DICT_CHECK: std::time::Duration = std::time::Duration::from_secs(2);

/// The files of a user dictionary directory, sorted, each with its size and
/// modification time: equal stamps mean nothing to reload.
pub(in crate::core) type DirStamp = Vec<(std::path::PathBuf, u64, Option<std::time::SystemTime>)>;

fn dir_stamp(dir: &std::path::Path) -> DirStamp {
    let mut files: DirStamp = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            m.is_file().then(|| (e.path(), m.len(), m.modified().ok()))
        })
        .collect();
    files.sort();
    files
}

/// Load and merge the files of `stamp`, earlier names first.
fn load_user_dicts(stamp: &DirStamp) -> Option<std::sync::Arc<Dictionary>> {
    let mut dicts = Vec::new();
    for (path, _, _) in stamp {
        match Dictionary::load_auto(path) {
            Ok(dict) => {
                debug!("User dictionary loaded from {:?}", path);
                dicts.push(dict);
            }
            Err(e) => debug!("Failed to load user dictionary from {:?}: {}", path, e),
        }
    }
    if dicts.is_empty() {
        return None;
    }
    match Dictionary::merge(dicts) {
        Ok(merged) => merged.map(std::sync::Arc::new),
        Err(e) => {
            debug!("Failed to merge user dictionaries: {}", e);
            None
        }
    }
}

/// Process-global cache of the system dictionary, keyed by its path: a server
/// shared by every app holds one engine per app, and reading the 200 MB
/// dictionary again for each would cost half a second and its size in memory.
static SYSTEM_DICT_CACHE: std::sync::Mutex<
    Option<(std::path::PathBuf, std::sync::Arc<Dictionary>)>,
> = std::sync::Mutex::new(None);

/// Converters produced by the background model-loading thread, handed to the
/// engine through the `model_loading` channel.
pub(super) struct LoadedConverters {
    pub kanji: KanaKanjiConverter,
    pub light_kanji: Option<KanaKanjiConverter>,
    pub rerank_kanji: Option<KanaKanjiConverter>,
}

/// A `[models]` key with the source it resolved to; the key is the name
/// the UI shows for the model.
type NamedSource = (String, ModelSource);

/// Load `source` as the converter shown as `name`, optionally setting the
/// thread count.
fn create_converter((name, source): &NamedSource, n_threads: u32) -> Result<KanaKanjiConverter> {
    let mut converter = KanaKanjiConverter::from_source(source, name)
        .with_context(|| format!("failed to load model '{name}'"))?;
    if n_threads > 0 {
        converter.set_n_threads(n_threads);
    }
    Ok(converter)
}

/// Load the conversion models. Runs on the background loading thread — it
/// may block on a model download, which must stay off the key-event thread.
/// A light-model failure is non-fatal (beam search is simply unavailable).
fn load_converters(
    main: NamedSource,
    light: Option<NamedSource>,
    rerank: Option<NamedSource>,
    n_threads: u32,
) -> Result<LoadedConverters> {
    let kanji = create_converter(&main, n_threads)?;
    tracing::info!("Main model loaded: {}", kanji.model_display_name());

    let light_kanji = light.and_then(|source| match create_converter(&source, n_threads) {
        Ok(converter) => {
            tracing::info!("Beam model loaded: {}", converter.model_display_name());
            Some(converter)
        }
        Err(e) => {
            tracing::warn!("Failed to initialize beam model: {e:#}");
            None
        }
    });
    let rerank_kanji = rerank.and_then(|source| match create_converter(&source, n_threads) {
        Ok(converter) => {
            tracing::info!("Rerank model loaded: {}", converter.model_display_name());
            Some(converter)
        }
        Err(e) => {
            tracing::warn!("Failed to initialize rerank model: {e:#}");
            None
        }
    });
    Ok(LoadedConverters {
        kanji,
        light_kanji,
        rerank_kanji,
    })
}

impl InputMethodEngine {
    /// Full engine initialization from user settings: system dictionary,
    /// user dictionaries, learning cache, and conversion models according
    /// to the configured strategy.
    ///
    /// Shared by the fcitx5 FFI (`karukan_engine_init`) and the stdio
    /// JSON-RPC server (`init` method). Dictionaries and the learning cache
    /// load synchronously (local files, fast); the models load on a
    /// background thread because resolving them can touch the network.
    /// Until they arrive (or if loading fails) the engine runs with what it
    /// has: romaji conversion, dictionaries, learning cache, rewriters.
    pub fn init_from_settings(&mut self, settings: &Settings) -> Result<()> {
        tracing::info!(
            "Karukan init: model={:?}, light_model={:?}, strategy={:?}",
            settings.conversion.model,
            settings.conversion.light_model,
            settings.conversion.strategy,
        );

        self.init_system_dictionary(settings.conversion.dict_path.as_deref());
        self.init_user_dictionaries();
        self.init_learning_cache(
            settings.learning.enabled,
            LearningConfig {
                max_entries: settings.learning.max_entries,
                max_surface_chars: settings.learning.max_surface_chars,
            },
        );

        self.spawn_model_loading(settings);
        Ok(())
    }

    /// Load the conversion models on a background thread; never blocks.
    ///
    /// The result arrives through the `model_loading` channel and is
    /// installed by `poll_loaded_models` on the next key event. A failure is
    /// logged on the loader thread and surfaces here only as a disconnected
    /// channel: the engine keeps running without a model.
    fn spawn_model_loading(&mut self, settings: &Settings) {
        if self.converters.kanji.is_some() || self.model_loading.is_some() {
            return;
        }

        let conv = &settings.conversion;
        // Light runs the light model alone in the main slot; only Adaptive
        // keeps a separate light model for beam search.
        let (main_key, light_key) = match conv.strategy {
            StrategyMode::Light => (&conv.light_model, None),
            StrategyMode::Main => (&conv.model, None),
            StrategyMode::Adaptive => (&conv.model, Some(&conv.light_model)),
        };
        let named = |key: &String| settings.model_source(key).map(|s| (key.clone(), s));
        let main = match named(main_key) {
            Ok(source) => source,
            Err(e) => {
                tracing::error!("invalid model settings, continuing without model: {e:#}");
                return;
            }
        };
        let light = light_key.and_then(|key| {
            named(key)
                .inspect_err(|e| {
                    tracing::warn!("invalid light_model settings, beam search unavailable: {e:#}")
                })
                .ok()
        });
        let rerank = (!conv.rerank_model.trim().is_empty() && conv.rerank_mode != RerankMode::Off)
            .then(|| {
                named(&conv.rerank_model)
                    .inspect_err(|e| {
                        tracing::warn!("invalid rerank_model settings, rerank disabled: {e:#}")
                    })
                    .ok()
            })
            .flatten();
        let n_threads = conv.n_threads;

        let (tx, rx) = mpsc::channel();
        self.model_loading = Some(rx);
        let spawned = std::thread::Builder::new()
            .name("karukan-model-load".to_string())
            .spawn(move || {
                match load_converters(main, light, rerank, n_threads) {
                    // A dead receiver just means the engine was dropped.
                    Ok(loaded) => drop(tx.send(loaded)),
                    Err(e) => {
                        tracing::error!("model loading failed, continuing without model: {e:#}");
                    }
                }
            });
        if let Err(e) = spawned {
            tracing::error!("failed to spawn model loading thread: {e}");
            self.model_loading = None;
        }
    }

    /// Install converters the background loader has finished. Non-blocking;
    /// called at the top of `process_key`. A disconnected channel means the
    /// loader failed (already logged) — clear it so `model_name` stops
    /// reporting "loading".
    pub(super) fn poll_loaded_models(&mut self) {
        let Some(rx) = &self.model_loading else {
            return;
        };
        match rx.try_recv() {
            Ok(loaded) => {
                self.converters.kanji = Some(loaded.kanji);
                self.converters.light_kanji = loaded.light_kanji;
                self.converters.rerank_kanji = loaded.rerank_kanji;
                self.model_loading = None;
                tracing::info!("Karukan init complete: {}", self.model_name());
            }
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => {
                self.model_loading = None;
            }
        }
    }

    /// Initialize the system dictionary for candidate lookup
    ///
    /// Uses `dict_path` from settings if specified, otherwise defaults to `data_dir/dict.bin`.
    /// If the file doesn't exist, the engine continues without a dictionary.
    pub fn init_system_dictionary(&mut self, dict_path: Option<&str>) {
        if self.dicts.system.is_some() {
            return;
        }

        let path = if let Some(p) = dict_path {
            std::path::PathBuf::from(p)
        } else if let Some(data_dir) = Settings::data_dir() {
            data_dir.join("dict.bin")
        } else {
            debug!("Could not determine data directory for system dictionary");
            return;
        };

        if !path.exists() {
            debug!("System dictionary not found at {:?}, skipping", path);
            return;
        }

        let mut cache = SYSTEM_DICT_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((p, dict)) = cache.as_ref()
            && *p == path
        {
            debug!("System dictionary resolved from process-level cache");
            self.dicts.system = Some(dict.clone());
            return;
        }
        match Dictionary::load(&path) {
            Ok(dict) => {
                debug!("System dictionary loaded from {:?}", path);
                let dict = std::sync::Arc::new(dict);
                *cache = Some((path, dict.clone()));
                self.dicts.system = Some(dict);
            }
            Err(e) => {
                debug!("Failed to load system dictionary from {:?}: {}", path, e);
            }
        }
    }

    /// Initialize the learning cache from disk.
    ///
    /// Loads `~/.local/share/karukan-im/learning.tsv` if it exists.
    /// If the file doesn't exist, creates an empty in-memory cache.
    /// `config.max_surface_chars` caps the surface length `record` accepts;
    /// entries already on disk are loaded regardless (they can be removed
    /// with Ctrl+Delete or by eviction).
    pub fn init_learning_cache(&mut self, enabled: bool, config: LearningConfig) {
        if !enabled || self.learning.is_some() {
            return;
        }
        self.init_corrections();

        let cache = match Settings::learning_file() {
            Some(path) if path.exists() => match LearningCache::load(&path, config) {
                Ok(cache) => {
                    debug!(
                        "Learning cache loaded from {:?} ({} entries)",
                        path,
                        cache.entry_count()
                    );
                    cache
                }
                Err(e) => {
                    debug!("Failed to load learning cache from {:?}: {}", path, e);
                    LearningCache::new(config)
                }
            },
            Some(path) => {
                debug!("Learning cache not found at {:?}, starting empty", path);
                LearningCache::new(config)
            }
            None => {
                debug!("Could not determine learning cache path");
                LearningCache::new(config)
            }
        };
        self.learning = Some(cache);
    }

    /// Initialize user dictionaries by scanning the user dictionary directory.
    ///
    /// All files in the directory are loaded with `Dictionary::load_auto()`
    /// (auto-detects KRKN binary or Mozc TSV). Files are loaded in sorted
    /// order; earlier files have higher priority after merging.
    ///
    /// Default directory: `~/.local/share/karukan-im/user_dicts/`
    pub fn init_user_dictionaries(&mut self) {
        if self.dicts.user.is_some() {
            return;
        }
        let Some(dir) = Settings::user_dict_dir() else {
            debug!("Could not determine user dictionary directory");
            return;
        };
        self.load_user_dictionaries_from(&dir);
    }

    /// Take the dictionaries `dir` holds now, from the process-global cache
    /// when another engine already read this state of the directory.
    pub(super) fn load_user_dictionaries_from(&mut self, dir: &std::path::Path) {
        let stamp = dir_stamp(dir);
        let mut cache = USER_DICT_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let user = match cache.as_ref() {
            Some((cached, user)) if *cached == stamp => user.clone(),
            _ => {
                let user = load_user_dicts(&stamp);
                debug!(
                    "User dictionaries read from {:?} ({} files)",
                    dir,
                    stamp.len()
                );
                *cache = Some((stamp.clone(), user.clone()));
                user
            }
        };
        self.dicts.user = user;
        self.dicts.user_dir = Some(dir.to_path_buf());
        self.dicts.user_stamp = Some(stamp);
    }

    /// A word registered while the server runs: when the user dictionary
    /// directory changed since it was read (looked at every couple of
    /// seconds, between words), read it again — no server restart.
    pub(super) fn reload_user_dictionaries_if_changed(&mut self) {
        // the directory they were read from: an engine that never read them
        // (tests, dictionary-less engines) looks at nothing
        let Some(dir) = self.dicts.user_dir.clone() else {
            return;
        };
        self.reload_user_dictionaries_in(&dir);
    }

    pub(super) fn reload_user_dictionaries_in(&mut self, dir: &std::path::Path) {
        // only an engine that read them: tests and dictionary-less engines
        // never pick up a directory of the machine they run on
        if self.dicts.user_stamp.is_none() {
            return;
        }
        if self
            .dicts
            .user_checked
            .is_some_and(|t| t.elapsed() < USER_DICT_CHECK)
        {
            return;
        }
        self.dicts.user_checked = Some(std::time::Instant::now());
        if self.dicts.user_stamp.as_ref() == Some(&dir_stamp(dir)) {
            return;
        }
        self.load_user_dictionaries_from(dir);
    }
}
