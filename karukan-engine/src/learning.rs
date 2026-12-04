//! Learning cache for remembering user-selected conversion results.
//!
//! Records which surface forms the user chose for each reading, and
//! boosts those candidates on subsequent conversions. Persisted as a
//! simple TSV file (`reading\tsurface\tfrequency\tlast_access`).

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, ErrorKind};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// A single learned conversion entry.
#[derive(Debug, Clone)]
pub struct LearningEntry {
    /// Surface form (e.g. "今日")
    pub surface: String,
    /// Number of times this surface was selected
    pub frequency: u32,
    /// Last selection time as Unix timestamp (seconds)
    pub last_access: u64,
}

/// Size limits for a [`LearningCache`].
///
/// Passed whole at construction ([`LearningCache::new`] /
/// [`LearningCache::load`]) so a caller can't apply one limit and forget the
/// other — there is no post-construction setter to miss.
#[derive(Debug, Clone, Copy)]
pub struct LearningConfig {
    /// Maximum number of total entries across all readings; lowest-score
    /// entries are evicted on save when over this limit.
    pub max_entries: usize,
    /// Maximum surface length (Unicode chars) that [`LearningCache::record`]
    /// accepts. Keeps whole-sentence live-conversion commits — one-off text
    /// that never matches again — out of the cache.
    pub max_surface_chars: usize,
}

impl LearningConfig {
    /// Default for [`max_entries`](Self::max_entries).
    pub const DEFAULT_MAX_ENTRIES: usize = 10_000;
    /// Default for [`max_surface_chars`](Self::max_surface_chars).
    pub const DEFAULT_MAX_SURFACE_CHARS: usize = 50;
}

impl Default for LearningConfig {
    fn default() -> Self {
        Self {
            max_entries: Self::DEFAULT_MAX_ENTRIES,
            max_surface_chars: Self::DEFAULT_MAX_SURFACE_CHARS,
        }
    }
}

/// In-memory cache of user learning data.
///
/// Keyed by reading (hiragana). Each reading maps to a list of surface
/// entries with frequency and recency metadata.
#[derive(Debug)]
pub struct LearningCache {
    entries: HashMap<String, Vec<LearningEntry>>,
    max_entries: usize,
    max_surface_chars: usize,
    dirty: bool,
    /// (reading, surface) pairs removed since the last save, so merging the
    /// file's entries in on save does not bring them back.
    removed: HashSet<(String, String)>,
}

impl LearningCache {
    /// Create an empty cache with the given limits.
    pub fn new(config: LearningConfig) -> Self {
        Self {
            entries: HashMap::new(),
            max_entries: config.max_entries,
            max_surface_chars: config.max_surface_chars,
            dirty: false,
            removed: HashSet::new(),
        }
    }

    /// Record a user selection. Increments frequency and updates last_access.
    ///
    /// Surfaces longer than `max_surface_chars` are skipped; see
    /// [`LearningConfig::max_surface_chars`] for why.
    pub fn record(&mut self, reading: &str, surface: &str) {
        if !self.accepts(reading, surface) {
            return;
        }
        let now = now_unix();
        self.removed
            .remove(&(reading.to_string(), surface.to_string()));
        let entries = self.entries.entry(reading.to_string()).or_default();

        if let Some(entry) = entries.iter_mut().find(|e| e.surface == surface) {
            entry.frequency = entry.frequency.saturating_add(1);
            entry.last_access = now;
        } else {
            entries.push(LearningEntry {
                surface: surface.to_string(),
                frequency: 1,
                last_access: now,
            });
        }
        self.dirty = true;
    }

    /// Remove every learned entry that would resurface `surface` for input
    /// `reading`: the exact-reading entry plus every longer reading with
    /// `reading` as a prefix (the [`prefix_lookup`](Self::prefix_lookup)
    /// fan-out) — an exact-only delete would leave a twin that pops back on
    /// the next conversion. Returns whether anything was removed; persisted
    /// at the next `save`.
    pub fn remove_suggestion(&mut self, reading: &str, surface: &str) -> bool {
        let mut removed = false;
        let gone = &mut self.removed;
        self.entries.retain(|r, entries| {
            if !r.starts_with(reading) {
                return true;
            }
            let before = entries.len();
            entries.retain(|e| e.surface != surface);
            if entries.len() != before {
                removed = true;
                gone.insert((r.clone(), surface.to_string()));
            }
            !entries.is_empty()
        });
        if removed {
            self.dirty = true;
        }
        removed
    }

    /// Every learned `(reading, entry)`, the most recently used first.
    pub fn all_entries(&self) -> Vec<(&str, &LearningEntry)> {
        let mut all: Vec<(&str, &LearningEntry)> = self
            .entries
            .iter()
            .flat_map(|(r, list)| list.iter().map(move |e| (r.as_str(), e)))
            .collect();
        all.sort_by(|a, b| {
            b.1.last_access
                .cmp(&a.1.last_access)
                .then_with(|| a.0.cmp(b.0))
                .then_with(|| a.1.surface.cmp(&b.1.surface))
        });
        all
    }

    /// Remove exactly the pair `(reading, surface)`, unlike
    /// [`remove_suggestion`](Self::remove_suggestion)'s fan-out: for a list the
    /// user edits entry by entry. Returns whether it was there.
    pub fn remove_entry(&mut self, reading: &str, surface: &str) -> bool {
        let Some(list) = self.entries.get_mut(reading) else {
            return false;
        };
        let before = list.len();
        list.retain(|e| e.surface != surface);
        if list.len() == before {
            return false;
        }
        if list.is_empty() {
            self.entries.remove(reading);
        }
        self.removed
            .insert((reading.to_string(), surface.to_string()));
        self.dirty = true;
        true
    }

    /// Re-spell the pair `(reading, surface)`, keeping its count and last use.
    /// A pair already learned under the new spelling takes the larger count
    /// and later use. Returns whether anything changed; false too when the old
    /// pair is not there or the new one could not be learned.
    pub fn edit_entry(
        &mut self,
        reading: &str,
        surface: &str,
        new_reading: &str,
        new_surface: &str,
    ) -> bool {
        if !self.accepts(new_reading, new_surface)
            || (reading == new_reading && surface == new_surface)
        {
            return false;
        }
        let Some(entry) = self
            .entries
            .get(reading)
            .and_then(|list| list.iter().find(|e| e.surface == surface))
            .cloned()
        else {
            return false;
        };
        self.remove_entry(reading, surface);
        self.merge_entry(
            new_reading,
            LearningEntry {
                surface: new_surface.to_string(),
                ..entry
            },
        );
        true
    }

    /// Take in the entries of TSV text in the file's format (an export): new
    /// pairs are added, a pair already learned takes the larger count and later
    /// use, so reading the same export twice changes nothing. Returns how many
    /// lines were taken in.
    pub fn import_tsv(&mut self, text: &str) -> usize {
        let mut taken = 0;
        for line in text.trim_start_matches('\u{feff}').lines() {
            if line.trim().is_empty() || line.trim_start().starts_with('#') {
                continue;
            }
            let Some((reading, entry)) = parse_line(line) else {
                continue;
            };
            if self.accepts(reading, &entry.surface) {
                self.merge_entry(reading, entry);
                taken += 1;
            }
        }
        taken
    }

    /// The cache as TSV text, in the file's format.
    pub fn to_tsv(&self) -> String {
        let mut readings: Vec<&String> = self.entries.keys().collect();
        readings.sort();
        let mut out = String::from("# karukan learning cache v1\n");
        for reading in readings {
            if has_separator(reading) {
                continue;
            }
            for e in &self.entries[reading] {
                if !has_separator(&e.surface) {
                    out.push_str(&format!(
                        "{reading}\t{}\t{}\t{}\n",
                        e.surface, e.frequency, e.last_access
                    ));
                }
            }
        }
        out
    }

    /// Whether the pair can be learned: both non-empty, no field or line
    /// separators, and the surface short enough.
    fn accepts(&self, reading: &str, surface: &str) -> bool {
        !reading.is_empty()
            && !surface.is_empty()
            && !has_separator(reading)
            && !has_separator(surface)
            && surface.chars().count() <= self.max_surface_chars
    }

    fn merge_entry(&mut self, reading: &str, entry: LearningEntry) {
        self.removed
            .remove(&(reading.to_string(), entry.surface.clone()));
        let list = self.entries.entry(reading.to_string()).or_default();
        match list.iter_mut().find(|e| e.surface == entry.surface) {
            Some(e) => {
                e.frequency = e.frequency.max(entry.frequency);
                e.last_access = e.last_access.max(entry.last_access);
            }
            None => list.push(entry),
        }
        self.dirty = true;
    }

    /// Exact-match lookup: returns `(surface, score)` pairs sorted by score descending.
    pub fn lookup(&self, reading: &str) -> Vec<(String, f64)> {
        let now = now_unix();
        let Some(entries) = self.entries.get(reading) else {
            return Vec::new();
        };
        let mut scored: Vec<(String, f64)> = entries
            .iter()
            .map(|e| (e.surface.clone(), score(e, now)))
            .collect();
        scored.sort_by(|a, b| b.1.total_cmp(&a.1));
        scored
    }

    /// Score of each of `surfaces` summed over every reading it was
    /// committed under: how much the text itself is used, whatever it was
    /// typed as. Surfaces never committed are absent.
    pub fn surface_scores<'a>(
        &self,
        surfaces: impl IntoIterator<Item = &'a str>,
    ) -> HashMap<String, f64> {
        let wanted: HashSet<&str> = surfaces.into_iter().collect();
        let now = now_unix();
        let mut scores = HashMap::new();
        for entry in self.entries.values().flatten() {
            if wanted.contains(entry.surface.as_str()) {
                *scores.entry(entry.surface.clone()).or_insert(0.0) += score(entry, now);
            }
        }
        scores
    }

    /// Prefix-match lookup: returns `(reading, surface, score)` triples
    /// for all readings that start with `prefix`, sorted by score descending.
    pub fn prefix_lookup(&self, prefix: &str) -> Vec<(String, String, f64)> {
        let now = now_unix();
        let mut results: Vec<(String, String, f64)> = Vec::new();
        for (reading, entries) in &self.entries {
            if reading.starts_with(prefix) {
                for entry in entries {
                    results.push((reading.clone(), entry.surface.clone(), score(entry, now)));
                }
            }
        }
        results.sort_by(|a, b| b.2.total_cmp(&a.2));
        results
    }

    /// Load a learning cache from a TSV file.
    ///
    /// Format: `reading\tsurface\tfrequency\tlast_access`
    /// Lines starting with `#` are comments.
    pub fn load(path: &Path, config: LearningConfig) -> anyhow::Result<Self> {
        let file = std::fs::File::open(path)?;
        let reader = std::io::BufReader::new(file);
        let mut cache = Self::new(config);

        for (idx, line) in reader.lines().enumerate() {
            let line = line?;
            let line = line.trim_end_matches(['\r', '\n']);
            let line = if idx == 0 {
                line.strip_prefix('\u{feff}').unwrap_or(line)
            } else {
                line
            };
            if line.trim().is_empty() || line.trim_start().starts_with('#') {
                continue;
            }
            let Some((reading, entry)) = parse_line(line) else {
                continue;
            };
            let list = cache.entries.entry(reading.to_string()).or_default();
            if let Some(existing) = list.iter_mut().find(|e| e.surface == entry.surface) {
                existing.frequency = existing.frequency.saturating_add(entry.frequency);
                existing.last_access = existing.last_access.max(entry.last_access);
            } else {
                list.push(entry);
            }
        }

        // Not dirty — just loaded from disk
        cache.dirty = false;
        Ok(cache)
    }

    /// Save the cache to a TSV file, evicting low-score entries if over capacity.
    ///
    /// Several processes may share the file (one server per application): what
    /// the file holds is merged in first, so entries another process saved
    /// since this one loaded survive, and the file is replaced atomically so a
    /// crash mid-write cannot leave it truncated.
    pub fn save(&mut self, path: &Path) -> anyhow::Result<()> {
        self.merge_from_disk(path)?;
        self.evict();

        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }

        let mut tmp_name = path.file_name().unwrap_or_default().to_os_string();
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        tmp_name.push(format!(".{}.{}.tmp", std::process::id(), seq));
        let tmp = path.with_file_name(tmp_name);
        if let Err(err) = std::fs::write(&tmp, self.to_tsv()) {
            let _ = std::fs::remove_file(&tmp);
            return Err(err.into());
        }
        // A reader (another server starting up) can hold the file for a moment, which
        // fails the replace on Windows: retry, then overwrite in place as a last resort.
        let mut replaced = false;
        for _ in 0..5 {
            if std::fs::rename(&tmp, path).is_ok() {
                replaced = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        if !replaced {
            let copied = std::fs::copy(&tmp, path);
            let _ = std::fs::remove_file(&tmp);
            copied?;
        }
        self.removed.clear();
        self.dirty = false;
        Ok(())
    }

    /// Take in the entries of the file at `path` that this cache lacks (and the
    /// larger count / later access of those it has), except the ones removed here.
    fn merge_from_disk(&mut self, path: &Path) -> anyhow::Result<()> {
        let config = LearningConfig {
            max_entries: self.max_entries,
            max_surface_chars: self.max_surface_chars,
        };
        let mut last_err = None;
        let mut loaded = None;
        for attempt in 0..5 {
            match Self::load(path, config) {
                Ok(disk) => {
                    loaded = Some(disk);
                    break;
                }
                Err(err) => {
                    if let Some(io_err) = err.downcast_ref::<std::io::Error>()
                        && io_err.kind() == ErrorKind::NotFound
                    {
                        return Ok(());
                    }
                    last_err = Some(err);
                    if attempt < 4 {
                        std::thread::sleep(std::time::Duration::from_millis(20));
                    }
                }
            }
        }
        let disk = match loaded {
            Some(disk) => disk,
            None => return Err(last_err.unwrap()),
        };
        for (reading, theirs) in disk.entries {
            for t in theirs {
                if self.removed.contains(&(reading.clone(), t.surface.clone())) {
                    continue;
                }
                let mine = self.entries.entry(reading.clone()).or_default();
                match mine.iter_mut().find(|e| e.surface == t.surface) {
                    Some(e) => {
                        e.frequency = e.frequency.max(t.frequency);
                        e.last_access = e.last_access.max(t.last_access);
                    }
                    None => mine.push(t),
                }
            }
        }
        Ok(())
    }

    /// Whether there are unsaved changes.
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Total number of (reading, surface) pairs across all readings.
    pub fn entry_count(&self) -> usize {
        self.entries.values().map(|v| v.len()).sum()
    }

    /// Evict lowest-score entries until total count is within `max_entries`.
    fn evict(&mut self) {
        let total = self.entry_count();
        if total <= self.max_entries {
            return;
        }

        let now = now_unix();
        // Collect all entries with their (reading, index, score)
        let mut all: Vec<(String, usize, f64)> = Vec::with_capacity(total);
        for (reading, entries) in &self.entries {
            for (i, entry) in entries.iter().enumerate() {
                all.push((reading.clone(), i, score(entry, now)));
            }
        }
        // Sort by score ascending (lowest first = eviction candidates)
        all.sort_by(|a, b| a.2.total_cmp(&b.2));

        let to_remove = total - self.max_entries;
        // Collect indices to remove, grouped by reading
        let mut remove_set: HashMap<String, Vec<usize>> = HashMap::new();
        for &(ref reading, idx, _) in all.iter().take(to_remove) {
            remove_set.entry(reading.clone()).or_default().push(idx);
        }

        // Remove entries in reverse index order to preserve indices
        for (reading, indices) in &mut remove_set {
            indices.sort_unstable();
            indices.reverse();
            if let Some(entries) = self.entries.get_mut(reading) {
                for &idx in indices.iter() {
                    if idx < entries.len() {
                        entries.remove(idx);
                    }
                }
                if entries.is_empty() {
                    self.entries.remove(reading);
                }
            }
        }
    }
}

/// Compute a candidate score: recency-weighted with frequency bonus.
///
/// Inspired by mozc's UserHistoryPredictor: recent selections rank higher,
/// with a logarithmic frequency term to reward repeated use.
fn score(entry: &LearningEntry, now: u64) -> f64 {
    let age_days = if now > entry.last_access {
        (now - entry.last_access) / 86400
    } else {
        0
    };
    let recency = 1.0 / (1.0 + age_days as f64);
    let freq = (entry.frequency as f64).ln_1p();
    recency * 10.0 + freq
}

/// Current time as Unix timestamp in seconds.
fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Whether `s` holds a character that separates fields or lines in the file.
fn has_separator(s: &str) -> bool {
    s.chars().any(|c| matches!(c, '\t' | '\n' | '\r'))
}

/// One line of the file: `reading\tsurface\tfrequency\tlast_access`.
fn parse_line(line: &str) -> Option<(&str, LearningEntry)> {
    let mut parts = line.trim_end_matches(['\r', '\n']).split('\t');
    let (reading, surface) = (parts.next()?, parts.next()?);
    let frequency = parts.next()?.parse().ok()?;
    let last_access = parts.next()?.parse().ok()?;
    (!reading.is_empty() && !surface.is_empty()).then(|| {
        (
            reading,
            LearningEntry {
                surface: surface.to_string(),
                frequency,
                last_access,
            },
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Config/cache with a custom entry limit and the default surface cap.
    fn config_with(max_entries: usize) -> LearningConfig {
        LearningConfig {
            max_entries,
            ..LearningConfig::default()
        }
    }

    fn cache_with(max_entries: usize) -> LearningCache {
        LearningCache::new(config_with(max_entries))
    }
    use tempfile::NamedTempFile;

    #[test]
    fn surface_scores_sum_over_readings() {
        let mut cache = LearningCache::new(LearningConfig::default());
        cache.record("こう", "高");
        cache.record("こう", "高");
        cache.record("たか", "高");
        cache.record("かさ", "嵩");
        let scores = cache.surface_scores(["高", "嵩", "鷹"]);
        assert!(scores["高"] > scores["嵩"]);
        assert!(!scores.contains_key("鷹"));
    }

    #[test]
    fn test_record_and_lookup() {
        let mut cache = cache_with(100);

        cache.record("きょう", "今日");
        cache.record("きょう", "京");
        cache.record("きょう", "今日"); // frequency bump

        let results = cache.lookup("きょう");
        assert_eq!(results.len(), 2);
        // "今日" should have higher score (frequency 2 vs 1)
        assert_eq!(results[0].0, "今日");
        assert_eq!(results[1].0, "京");
    }

    #[test]
    fn test_lookup_empty() {
        let cache = cache_with(100);
        let results = cache.lookup("きょう");
        assert!(results.is_empty());
    }

    #[test]
    fn test_prefix_lookup() {
        let mut cache = cache_with(100);
        cache.record("きょう", "今日");
        cache.record("きょうと", "京都");
        cache.record("あした", "明日");

        let results = cache.prefix_lookup("きょう");
        assert_eq!(results.len(), 2);
        // Both "きょう" and "きょうと" should match
        let readings: Vec<&str> = results.iter().map(|(r, _, _)| r.as_str()).collect();
        assert!(readings.contains(&"きょう"));
        assert!(readings.contains(&"きょうと"));
    }

    #[test]
    fn test_prefix_lookup_no_match() {
        let mut cache = cache_with(100);
        cache.record("きょう", "今日");
        let results = cache.prefix_lookup("あ");
        assert!(results.is_empty());
    }

    #[test]
    fn test_save_and_load() {
        let mut cache = cache_with(100);
        cache.record("きょう", "今日");
        cache.record("きょう", "今日");
        cache.record("きょう", "京");
        cache.record("あした", "明日");

        let file = NamedTempFile::new().unwrap();
        let path = file.path().to_path_buf();

        cache.save(&path).unwrap();
        assert!(!cache.is_dirty());

        let loaded = LearningCache::load(&path, config_with(100)).unwrap();
        assert!(!loaded.is_dirty());
        assert_eq!(loaded.entry_count(), 3);

        let results = loaded.lookup("きょう");
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].0, "今日"); // frequency 2
    }

    #[test]
    fn save_keeps_what_another_process_saved_meanwhile() {
        // two servers load the same (empty) file; each learns something else
        let file = NamedTempFile::new().unwrap();
        let path = file.path().to_path_buf();
        let mut a = LearningCache::load(&path, config_with(100)).unwrap();
        let mut b = LearningCache::load(&path, config_with(100)).unwrap();
        b.record("きょう", "経");
        b.save(&path).unwrap();
        a.record("あす", "明日");
        a.save(&path).unwrap(); // used to replace the file with a's view alone

        let merged = LearningCache::load(&path, config_with(100)).unwrap();
        assert_eq!(merged.entry_count(), 2);
        assert_eq!(merged.lookup("きょう")[0].0, "経");
        // and a itself carries b's entry from now on
        assert_eq!(a.entry_count(), 2);
    }

    #[test]
    fn save_does_not_bring_back_a_removed_entry() {
        let file = NamedTempFile::new().unwrap();
        let path = file.path().to_path_buf();
        let mut a = LearningCache::load(&path, config_with(100)).unwrap();
        a.record("きょう", "経");
        a.record("あす", "明日");
        a.save(&path).unwrap();
        assert!(a.remove_suggestion("きょう", "経"));
        a.save(&path).unwrap(); // the file still has it when this save merges
        let loaded = LearningCache::load(&path, config_with(100)).unwrap();
        assert_eq!(loaded.entry_count(), 1);
        assert!(loaded.lookup("きょう").is_empty());
    }

    #[test]
    fn test_dirty_flag() {
        let mut cache = cache_with(100);
        assert!(!cache.is_dirty());

        cache.record("きょう", "今日");
        assert!(cache.is_dirty());

        let file = NamedTempFile::new().unwrap();
        cache.save(file.path()).unwrap();
        assert!(!cache.is_dirty());
    }

    #[test]
    fn test_eviction() {
        let mut cache = cache_with(3);

        // Add 5 entries
        cache.record("a", "A");
        cache.record("b", "B");
        cache.record("c", "C");
        cache.record("d", "D");
        cache.record("e", "E");

        // Boost some to give them higher scores
        cache.record("a", "A");
        cache.record("a", "A");
        cache.record("c", "C");

        let file = NamedTempFile::new().unwrap();
        cache.save(file.path()).unwrap();

        // After eviction, should be at most 3 entries
        assert!(cache.entry_count() <= 3);
    }

    #[test]
    fn test_score_recency() {
        let now = now_unix();
        let recent = LearningEntry {
            surface: "A".to_string(),
            frequency: 1,
            last_access: now,
        };
        let old = LearningEntry {
            surface: "B".to_string(),
            frequency: 1,
            last_access: now.saturating_sub(30 * 86400), // 30 days ago
        };
        assert!(score(&recent, now) > score(&old, now));
    }

    #[test]
    fn test_score_frequency() {
        let now = now_unix();
        let high_freq = LearningEntry {
            surface: "A".to_string(),
            frequency: 100,
            last_access: now,
        };
        let low_freq = LearningEntry {
            surface: "B".to_string(),
            frequency: 1,
            last_access: now,
        };
        assert!(score(&high_freq, now) > score(&low_freq, now));
    }

    #[test]
    fn test_load_nonexistent_file() {
        let result = LearningCache::load(Path::new("/nonexistent/path"), config_with(100));
        assert!(result.is_err());
    }

    #[test]
    fn test_tsv_format() {
        let mut cache = cache_with(100);
        cache.record("きょう", "今日");

        let file = NamedTempFile::new().unwrap();
        cache.save(file.path()).unwrap();

        let content = std::fs::read_to_string(file.path()).unwrap();
        assert!(content.starts_with("# karukan learning cache v1"));
        assert!(content.contains("きょう\t今日\t1\t"));
    }

    #[test]
    fn test_tsv_comments_and_blanks_ignored() {
        let file = NamedTempFile::new().unwrap();
        std::fs::write(
            file.path(),
            "# comment\n\nきょう\t今日\t5\t1700000000\n# another comment\n",
        )
        .unwrap();

        let cache = LearningCache::load(file.path(), config_with(100)).unwrap();
        assert_eq!(cache.entry_count(), 1);
        let results = cache.lookup("きょう");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, "今日");
    }

    #[test]
    fn test_remove_suggestion_last_surface_drops_reading() {
        let mut cache = cache_with(100);
        cache.record("きょう", "今日");

        assert!(cache.remove_suggestion("きょう", "今日"));
        assert_eq!(cache.entry_count(), 0);
        assert!(cache.lookup("きょう").is_empty());
        assert!(cache.prefix_lookup("き").is_empty());
    }

    #[test]
    fn test_remove_suggestion_clears_exact_and_prefix_twins() {
        let mut cache = cache_with(100);
        cache.record("あい", "藍");
        cache.record("あいさ", "藍"); // same surface, longer reading (a twin)
        cache.record("あい", "愛"); // different surface under the same reading
        cache.record("うみ", "藍"); // same surface, unrelated reading

        let file = NamedTempFile::new().unwrap();
        cache.save(file.path()).unwrap();
        assert!(!cache.is_dirty());

        assert!(cache.remove_suggestion("あい", "藍"));
        assert!(cache.is_dirty(), "removal must mark the cache dirty");

        // Both the exact entry and the prefix twin are gone...
        assert!(cache.lookup("あい").iter().all(|(s, _)| s != "藍"));
        assert!(cache.lookup("あいさ").is_empty());
        // ...but a different surface under the same reading survives...
        assert!(cache.lookup("あい").iter().any(|(s, _)| s == "愛"));
        // ...and the same surface under an unrelated reading is untouched.
        assert!(cache.lookup("うみ").iter().any(|(s, _)| s == "藍"));
    }

    #[test]
    fn test_remove_suggestion_nonexistent_is_noop() {
        let mut cache = cache_with(100);
        cache.record("あい", "藍");

        let file = NamedTempFile::new().unwrap();
        cache.save(file.path()).unwrap();

        assert!(!cache.remove_suggestion("あい", "愛"));
        assert!(!cache.remove_suggestion("かき", "柿"));
        assert!(!cache.is_dirty(), "no-op removal must not mark dirty");
    }

    #[test]
    fn test_record_skips_long_surface() {
        let mut cache = LearningCache::new(LearningConfig {
            max_entries: 100,
            max_surface_chars: 5,
        });

        cache.record("あ", &"漢".repeat(6));
        assert_eq!(cache.entry_count(), 0);
        assert!(!cache.is_dirty());

        // Boundary: exactly max_surface_chars is accepted.
        cache.record("あ", &"漢".repeat(5));
        assert_eq!(cache.entry_count(), 1);
    }

    #[test]
    fn test_record_ignores_reading_length() {
        let mut cache = LearningCache::new(LearningConfig {
            max_entries: 100,
            max_surface_chars: 5,
        });

        // Only the surface is capped; a long reading with a short surface
        // is fine (e.g. a long kana reading converting to a short word).
        cache.record(&"あ".repeat(30), "短い");
        assert_eq!(cache.entry_count(), 1);
    }

    #[test]
    fn test_default_max_surface_chars() {
        let mut cache = cache_with(100);

        cache.record(
            "よみ",
            &"あ".repeat(LearningConfig::DEFAULT_MAX_SURFACE_CHARS + 1),
        );
        assert_eq!(cache.entry_count(), 0);

        cache.record(
            "よみ",
            &"あ".repeat(LearningConfig::DEFAULT_MAX_SURFACE_CHARS),
        );
        assert_eq!(cache.entry_count(), 1);
    }

    #[test]
    fn test_tsv_malformed_lines_skipped() {
        let file = NamedTempFile::new().unwrap();
        std::fs::write(
            file.path(),
            "きょう\t今日\t5\t1700000000\nmalformed_line\nきょう\t京\tbad\t1700000000\n",
        )
        .unwrap();

        let cache = LearningCache::load(file.path(), config_with(100)).unwrap();
        // Only the first valid line should be loaded
        assert_eq!(cache.entry_count(), 1);
    }

    #[test]
    fn test_record_ignores_tsv_control_chars_and_load_merges_duplicates() {
        let mut cache = cache_with(100);
        cache.record("き\tょう", "今日");
        cache.record("きょう", "今\n日");
        assert_eq!(cache.entry_count(), 0);

        let file = NamedTempFile::new().unwrap();
        std::fs::write(
            file.path(),
            "\u{feff}きょう\t今日\t2\t100\nきょう\t今日\t3\t200\n",
        )
        .unwrap();
        let loaded = LearningCache::load(file.path(), config_with(100)).unwrap();
        assert_eq!(loaded.entry_count(), 1);
        let hits = loaded.lookup("きょう");
        assert_eq!(hits[0].0, "今日");
        let entries = &loaded.entries["きょう"];
        assert_eq!(entries[0].surface, "今日");
        assert_eq!(entries[0].frequency, 5);
        assert_eq!(entries[0].last_access, 200);
    }

    #[test]
    fn all_entries_come_newest_first_and_one_pair_is_removed_exactly() {
        let mut cache = cache_with(100);
        cache.import_tsv("こん\t今\t1\t100\nこんばん\t今\t1\t300\nあす\t明日\t2\t200\n");
        let order: Vec<(&str, &str)> = cache
            .all_entries()
            .iter()
            .map(|(r, e)| (*r, e.surface.as_str()))
            .collect();
        assert_eq!(
            order,
            [("こんばん", "今"), ("あす", "明日"), ("こん", "今")]
        );

        // unlike remove_suggestion, the longer reading with the same surface stays
        assert!(cache.remove_entry("こん", "今"));
        assert!(!cache.remove_entry("こん", "今"));
        assert_eq!(cache.entry_count(), 2);
        assert_eq!(cache.lookup("こんばん")[0].0, "今");
    }

    #[test]
    fn an_edit_keeps_the_count_and_survives_a_save() {
        let file = NamedTempFile::new().unwrap();
        std::fs::write(file.path(), "きょう\t協\t7\t100\n").unwrap();
        let mut cache = LearningCache::load(file.path(), config_with(100)).unwrap();
        assert!(!cache.edit_entry("きょう", "協", "きょう", "協"));
        assert!(!cache.edit_entry("きょう", "ない", "きょう", "今日"));
        assert!(!cache.edit_entry("きょう", "協", "", "今日"));
        assert!(cache.edit_entry("きょう", "協", "きょう", "今日"));
        cache.save(file.path()).unwrap(); // the old pair must not come back from disk

        let loaded = LearningCache::load(file.path(), config_with(100)).unwrap();
        assert_eq!(loaded.entry_count(), 1);
        let entry = &loaded.entries["きょう"][0];
        assert_eq!(entry.surface, "今日");
        assert_eq!((entry.frequency, entry.last_access), (7, 100));
    }

    #[test]
    fn importing_an_export_twice_changes_nothing() {
        let mut cache = cache_with(100);
        cache.record("きょう", "今日");
        cache.record("きょう", "今日");
        let export = cache.to_tsv();

        let mut other = cache_with(100);
        other.record("あす", "明日");
        assert_eq!(other.import_tsv(&format!("\u{feff}{export}bad line\n")), 1);
        other.import_tsv(&export);
        assert_eq!(other.entry_count(), 2);
        assert_eq!(other.entries["きょう"][0].frequency, 2);

        // a removed pair comes back when imported again
        assert!(other.remove_entry("きょう", "今日"));
        other.import_tsv(&export);
        assert_eq!(other.entry_count(), 2);
    }
}
