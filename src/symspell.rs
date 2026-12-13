use std::collections::HashMap;
use std::collections::hash_map::{DefaultHasher, Entry};
use std::collections::{HashSet, VecDeque};
use std::fs::File;
use std::hash::{Hash, Hasher};
use std::io::{BufRead, BufReader};
use std::sync::Arc;

use crate::composition::Composition;
use crate::edit_distance;
use crate::string_strategy::StringStrategy;
use crate::suggestion::Suggestion;

#[derive(Eq, PartialEq, Debug)]
pub enum Verbosity {
    Top,
    Closest,
    All,
}

const DEFAULT_DISTANCE: i64 = 2;
const DEFAULT_PREFIX_LENGTH: i64 = 7;

#[derive(derive_builder::Builder, PartialEq)]
#[builder(build_fn(validate = "Self::validate"))]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SymSpell<T: StringStrategy> {
    /// Maximum edit distance for doing lookups.
    #[builder(default = "DEFAULT_DISTANCE")]
    max_dictionary_edit_distance: i64,
    /// The length of word prefixes used for spell checking.
    #[builder(default = "DEFAULT_PREFIX_LENGTH")]
    prefix_length: i64,
    /// The minimum frequency count for dictionary words to be considered correct spellings.
    #[builder(default = "1")]
    count_threshold: i64,

    //// number of all words in the corpus used to generate the
    //// frequency dictionary. This is used to calculate the word
    //// occurrence probability p from word counts c : p=c/N. N equals
    //// the sum of all counts c in the dictionary only if the
    //// dictionary is complete, but not if the dictionary is
    //// truncated or filtered
    #[builder(default = "1_024_908_267_229", setter(skip))]
    corpus_word_count: i64,

    #[builder(default = "0", setter(skip))]
    max_length: i64,
    #[builder(default = "HashMap::new()", setter(skip))]
    deletes: HashMap<u64, Vec<Arc<str>>>,
    #[builder(default = "HashMap::new()", setter(skip))]
    words: HashMap<Arc<str>, i64>,
    #[builder(default = "HashMap::new()", setter(skip))]
    bigrams: HashMap<Box<str>, i64>,
    #[builder(default = "i64::MAX", setter(skip))]
    bigram_min_count: i64,
    #[builder(default = "T::new()", setter(skip))]
    string_strategy: T,
}

impl<T: StringStrategy> SymSpellBuilder<T> {
    fn validate(&self) -> Result<(), String> {
        let distance = self
            .max_dictionary_edit_distance
            .unwrap_or(DEFAULT_DISTANCE);
        if distance < 0 || self.count_threshold.is_some_and(|count| count < 0) {
            return Err("edit distance and count threshold must be nonnegative".into());
        }
        if self.prefix_length.unwrap_or(DEFAULT_PREFIX_LENGTH) <= distance {
            return Err("prefix_length must exceed max_dictionary_edit_distance".into());
        }
        Ok(())
    }
}

impl<T: StringStrategy> Default for SymSpell<T> {
    fn default() -> SymSpell<T> {
        SymSpellBuilder::default().build().unwrap()
    }
}

fn read_dictionary(corpus: &str, mut load_line: impl FnMut(&str)) -> bool {
    let Ok(file) = File::open(corpus) else {
        return false;
    };
    for line in BufReader::new(file).lines() {
        let Ok(line) = line else {
            return false;
        };
        load_line(&line);
    }
    true
}

impl<T: StringStrategy> SymSpell<T> {
    pub(crate) fn check_distance(&self, distance: i64) -> Result<(), &'static str> {
        if !(0..=self.max_dictionary_edit_distance).contains(&distance) {
            return Err("max_edit_distance must be between 0 and max_dictionary_edit_distance");
        }
        Ok(())
    }

    /// Load multiple dictionary entries from a file of word/frequency count pairs.
    /// Returns false on I/O errors. Malformed lines are skipped.
    ///
    /// # Arguments
    ///
    /// * `corpus` - The path+filename of the file.
    /// * `term_index` - The column position of the word.
    /// * `count_index` - The column position of the frequency count.
    /// * `separator` - Separator between word and frequency
    pub fn load_dictionary(
        &mut self,
        corpus: &str,
        term_index: i64,
        count_index: i64,
        separator: &str,
    ) -> bool {
        read_dictionary(corpus, |line| {
            self.load_dictionary_line(line, term_index, count_index, separator);
        })
    }

    /// Load single dictionary entry from word/frequency count pair.
    /// Returns false for missing fields or invalid counts.
    ///
    /// # Arguments
    ///
    /// * `line` - word/frequency pair.
    /// * `term_index` - The column position of the word.
    /// * `count_index` - The column position of the frequency count.
    /// * `separator` - Separator between word and frequency
    pub fn load_dictionary_line(
        &mut self,
        line: &str,
        term_index: i64,
        count_index: i64,
        separator: &str,
    ) -> bool {
        let Some((key, count)) = self.parse_entry(line, term_index, count_index, separator, false)
        else {
            return false;
        };
        self.create_dictionary_entry(key, count);
        true
    }

    /// Load multiple bigram entries from a file of bigram/frequency count pairs.
    /// Returns false on I/O errors. Malformed lines are skipped.
    ///
    /// # Arguments
    ///
    /// * `corpus` - The path+filename of the file.
    /// * `term_index` - The column position of the word.
    /// * `count_index` - The column position of the frequency count.
    /// * `separator` - Separator between word and frequency
    pub fn load_bigram_dictionary(
        &mut self,
        corpus: &str,
        term_index: i64,
        count_index: i64,
        separator: &str,
    ) -> bool {
        read_dictionary(corpus, |line| {
            self.load_bigram_dictionary_line(line, term_index, count_index, separator);
        })
    }

    /// Load single dictionary entry from bigram/frequency count pair.
    /// Returns false for missing fields or invalid counts.
    ///
    /// # Arguments
    ///
    /// * `line` - bigram/frequency pair.
    /// * `term_index` - The column position of the word.
    /// * `count_index` - The column position of the frequency count.
    /// * `separator` - Separator between word and frequency
    pub fn load_bigram_dictionary_line(
        &mut self,
        line: &str,
        term_index: i64,
        count_index: i64,
        separator: &str,
    ) -> bool {
        let Some((key, count)) =
            self.parse_entry(line, term_index, count_index, separator, separator == " ")
        else {
            return false;
        };
        self.bigrams.insert(key.into_boxed_str(), count);
        self.bigram_min_count = self.bigram_min_count.min(count);
        true
    }

    fn parse_entry(
        &self,
        line: &str,
        term_index: i64,
        count_index: i64,
        separator: &str,
        two_words: bool,
    ) -> Option<(String, i64)> {
        if term_index == count_index
            || (two_words && term_index.checked_add(1) == Some(count_index))
        {
            return None;
        }
        let mut fields = line.split(separator);
        let count = fields
            .clone()
            .nth(usize::try_from(count_index).ok()?)?
            .parse()
            .ok()?;
        let first = fields
            .nth(usize::try_from(term_index).ok()?)
            .filter(|s| !s.is_empty())?;
        if count < 0 {
            return None;
        }
        let key = if two_words {
            let second = fields.next().filter(|s| !s.is_empty())?;
            self.string_strategy.prepare(&format!("{first} {second}"))
        } else {
            self.string_strategy.prepare(first)
        };
        Some((key, count))
    }

    /// Find suggested spellings for a given input word, using the maximum
    /// edit distance specified during construction of the SymSpell dictionary.
    ///
    /// # Arguments
    ///
    /// * `input` - The word being spell checked.
    /// * `verbosity` - The value controlling the quantity/closeness of the returned suggestions.
    /// * `max_edit_distance` - The maximum edit distance between input and suggested words.
    ///
    /// # Examples
    ///
    /// ```
    /// use symspell::{SymSpell, AsciiStringStrategy, Verbosity};
    ///
    /// let mut symspell: SymSpell<AsciiStringStrategy> = SymSpell::default();
    /// symspell.load_dictionary("data/frequency_dictionary_en_82_765.txt", 0, 1, " ");
    /// symspell.lookup("whatver", Verbosity::Top, 2);
    /// ```
    pub fn lookup(
        &self,
        input: &str,
        verbosity: Verbosity,
        max_edit_distance: i64,
    ) -> Vec<Suggestion> {
        self.check_distance(max_edit_distance).unwrap();

        let prepared = self.string_strategy.prepare(input);
        let input = prepared.as_str();
        let input_len = self.string_strategy.len(input) as i64;
        let mut suggestions = Vec::new();
        if input_len - max_edit_distance > self.max_length {
            return suggestions;
        }

        if let Some(&count) = self
            .words
            .get(input)
            .filter(|&&c| c >= self.count_threshold)
        {
            suggestions.push(Suggestion::new(input, 0, count));
            if verbosity != Verbosity::All {
                return suggestions;
            }
        }
        if max_edit_distance == 0 {
            return suggestions;
        }

        let prefix_len = input_len.min(self.prefix_length);
        let prefix = self.string_strategy.slice(input, 0, prefix_len as usize);
        let mut candidates = VecDeque::from([prefix]);
        let mut seen_deletes = HashSet::new();
        let mut seen_words = HashSet::new();
        let mut limit = max_edit_distance;

        // Visit deletes breadth-first. Once a closer match lowers the limit,
        // deeper candidates can no longer improve Top or Closest.
        while let Some(candidate) = candidates.pop_front() {
            let candidate_len = self.string_strategy.len(&candidate) as i64;
            let depth = prefix_len - candidate_len;
            if depth > limit {
                break;
            }

            if let Some(words) = self.deletes.get(&self.get_string_hash(&candidate)) {
                for word in words {
                    let term = word.as_ref();
                    let len = self.string_strategy.len(term) as i64;
                    if term == input
                        || (len - input_len).abs() > limit
                        || len.min(self.prefix_length) - candidate_len > limit
                        || !seen_words.insert(term)
                    {
                        continue;
                    }

                    let distance = if candidate_len == 0 {
                        input_len.max(len)
                    } else {
                        edit_distance::distance(input, term, limit)
                    };
                    if distance < 0 || distance > limit {
                        continue;
                    }

                    let count = self.words[term];
                    if verbosity != Verbosity::All {
                        if distance < limit {
                            suggestions.clear();
                            limit = distance;
                        } else if verbosity == Verbosity::Top && !suggestions.is_empty() {
                            if suggestions[0].count >= count {
                                continue;
                            }
                            suggestions.clear();
                        }
                    }
                    suggestions.push(Suggestion::new(term, distance, count));
                }
            }

            if depth < limit {
                for i in 0..candidate_len {
                    let delete = self.string_strategy.remove(&candidate, i as usize);
                    if seen_deletes.insert(delete.clone()) {
                        candidates.push_back(delete);
                    }
                }
            }
        }
        suggestions.sort();
        suggestions
    }

    /// Find suggested spellings for a given input sentence, using the maximum
    /// edit distance specified during construction of the SymSpell dictionary.
    ///
    /// # Arguments
    ///
    /// * `input` - The sentence being spell checked.
    /// * `max_edit_distance` - The maximum edit distance between input and suggested words.
    ///
    /// # Examples
    ///
    /// ```
    /// use symspell::{SymSpell, AsciiStringStrategy};
    ///
    /// let mut symspell: SymSpell<AsciiStringStrategy> = SymSpell::default();
    /// symspell.load_dictionary("data/frequency_dictionary_en_82_765.txt", 0, 1, " ");
    /// symspell.lookup_compound("whereis th elove", 2);
    /// ```
    pub fn lookup_compound(&self, input: &str, edit_distance_max: i64) -> Vec<Suggestion> {
        self.check_distance(edit_distance_max).unwrap();
        let prepared = self.string_strategy.prepare(input).to_lowercase();
        let mut parts: Vec<Suggestion> = Vec::new();
        let mut previous = None;

        for term in prepared.split_whitespace() {
            let single = self.lookup(term, Verbosity::Top, edit_distance_max).pop();
            let term_len = self.string_strategy.len(term);
            // The integer estimate 10 / 10^length is zero for all longer words.
            let unknown_count = i64::from(term_len == 1);

            if let Some(prev) = previous.take() {
                let joined = format!("{prev}{term}");
                if let Some(mut combined) = self
                    .lookup(&joined, Verbosity::Top, edit_distance_max)
                    .pop()
                {
                    let last = parts.last_mut().unwrap();
                    let (distance, count) = single
                        .as_ref()
                        .map_or((edit_distance_max + 1, unknown_count), |s| {
                            (s.distance, s.count)
                        });
                    combined.distance += 1; // removed space
                    let separate_distance = last.distance + distance;
                    if combined.distance < separate_distance
                        || (combined.distance == separate_distance
                            && i128::from(combined.count) * i128::from(self.corpus_word_count)
                                > i128::from(last.count) * i128::from(count))
                    {
                        *last = combined;
                        continue;
                    }
                }
            }
            previous = Some(term);

            if let Some(exact @ Suggestion { distance: 0, .. }) = single {
                parts.push(exact);
                continue;
            }

            // Both halves must be within reach of a dictionary word.
            let limit = (self.max_length + edit_distance_max) as usize;
            let mut best = single.clone();
            for j in term_len.saturating_sub(limit).max(1)..term_len.min(limit + 1) {
                let first = self.string_strategy.slice(term, 0, j);
                let Some(left) = self.lookup(&first, Verbosity::Top, edit_distance_max).pop()
                else {
                    continue;
                };
                let second = self.string_strategy.suffix(term, j);
                let Some(right) = self
                    .lookup(&second, Verbosity::Top, edit_distance_max)
                    .pop()
                else {
                    continue;
                };
                let split = format!("{} {}", left.term, right.term);
                let mut distance = edit_distance::distance(term, &split, edit_distance_max);
                if distance < 0 {
                    distance = edit_distance_max + 1;
                }
                if best.as_ref().is_some_and(|s| distance > s.distance) {
                    continue;
                }
                let count = match self.bigrams.get(split.as_str()) {
                    Some(&frequency) => match &single {
                        // Favor a known bigram that retains the single-word correction.
                        Some(s) if left.term == s.term || right.term == s.term => {
                            frequency.max(s.count.saturating_add(1))
                        }
                        _ => frequency,
                    },
                    None => {
                        // Estimate the joint frequency assuming independent words.
                        let estimate =
                            left.count as f64 / self.corpus_word_count as f64 * right.count as f64;
                        self.bigram_min_count.min(estimate as i64)
                    }
                };
                if best
                    .as_ref()
                    .is_none_or(|s| distance < s.distance || count > s.count)
                {
                    best = Some(Suggestion::new(split, distance, count));
                }
            }
            parts.push(
                best.unwrap_or_else(|| Suggestion::new(term, edit_distance_max + 1, unknown_count)),
            );
        }

        let mut parts = parts.into_iter();
        let mut result = parts.next().unwrap_or_else(Suggestion::empty);
        if parts.len() > 0 {
            let mut count = result.count as f64;
            for part in parts {
                result.term.push(' ');
                result.term.push_str(&part.term);
                count *= part.count as f64 / self.corpus_word_count as f64;
            }
            result.count = count as i64;
        }
        result.distance = edit_distance::distance(input, &result.term, i64::MAX);
        vec![result]
    }

    /// Splits the input into words and corrects spelling within each word.
    /// Use distance zero to insert spaces without changing spelling.
    ///
    /// # Arguments
    ///
    /// * `input` - The word being segmented.
    /// * `max_edit_distance` - The maximum edit distance between input and suggested words.
    ///
    /// # Examples
    ///
    /// ```
    /// use symspell::{SymSpell, UnicodeStringStrategy, Verbosity};
    ///
    /// let mut symspell: SymSpell<UnicodeStringStrategy> = SymSpell::default();
    /// symspell.load_dictionary("data/frequency_dictionary_en_82_765.txt", 0, 1, " ");
    /// symspell.word_segmentation("itwas", 2);
    /// ```
    pub fn word_segmentation(&self, input: &str, max_edit_distance: i64) -> Composition {
        self.check_distance(max_edit_distance).unwrap();
        let prepared = self.string_strategy.prepare(input);
        let input = prepared.trim();
        if input.is_empty() {
            return Composition::empty();
        }
        let corpus_log = (self.corpus_word_count as f64).log10();
        let len = input.chars().count();
        if self.max_length == 0 {
            return Composition {
                segmented_string: input.to_owned(),
                distance_sum: len as i64,
                prob_log_sum: 1.0 - len as f64 - corpus_log,
            };
        }

        // Store only the last word and predecessor of each best prefix.
        // Reconstruct the sentence once, after scoring all possible boundaries.
        #[derive(Default, Clone)]
        struct Step {
            previous: usize,
            word: String,
            distance: i64,
            spelling_edits: i64,
            probability: f64,
        }
        let mut best = vec![None; len + 1];
        best[0] = Some(Step::default());
        let max_len = (self.max_length + max_edit_distance) as usize;
        for (start, (offset, ch)) in input.char_indices().enumerate() {
            let Some(prefix) = &best[start] else { continue };
            let mut cost = prefix.distance + i64::from(start != 0 && !ch.is_whitespace());
            let probability = prefix.probability;
            let prior_edits = prefix.spelling_edits;
            let mut part = String::new();
            let mut part_len = 0;
            for (i, c) in input[offset..].chars().enumerate() {
                if c.is_whitespace() {
                    cost += i64::from(i != 0);
                    continue;
                }
                part_len += 1;
                if part_len > max_len {
                    break;
                }
                part.push(c);
                let end = start + i + 1;
                let current = &mut best[end];
                let limit = current.as_ref().map_or(max_edit_distance, |s| {
                    max_edit_distance.min(s.distance - cost)
                });
                if limit < 0 {
                    continue;
                }
                let suggestion = self.lookup(&part, Verbosity::Top, limit).pop();
                let (edits, log_prob) = match &suggestion {
                    Some(s) => (s.distance, (s.count as f64).log10() - corpus_log),
                    None => (part_len as i64, 1.0 - part_len as f64 - corpus_log),
                };
                let distance = cost + edits;
                let score = probability + log_prob;
                // On equal cost, prefer inserting a space to changing a word.
                let spelling_edits = prior_edits + edits;
                if current.as_ref().is_none_or(|s| {
                    (distance, spelling_edits) < (s.distance, s.spelling_edits)
                        || ((distance, spelling_edits) == (s.distance, s.spelling_edits)
                            && score > s.probability)
                }) {
                    *current = Some(Step {
                        previous: start,
                        word: suggestion.map_or_else(|| part.clone(), |s| s.term),
                        distance,
                        spelling_edits,
                        probability: score,
                    });
                }
            }
        }

        let last = best[len].as_ref().unwrap();
        let mut words = Vec::new();
        let mut end = len;
        while end > 0 {
            let step = best[end].as_ref().unwrap();
            words.push(step.word.as_str());
            end = step.previous;
        }
        words.reverse();
        Composition {
            segmented_string: words.join(" "),
            distance_sum: last.distance,
            prob_log_sum: last.probability,
        }
    }

    fn create_dictionary_entry(&mut self, key: String, count: i64) {
        // Keep counts for rare words, but index them only once they qualify.
        let key: Arc<str> = key.into();
        let total = match self.words.entry(Arc::clone(&key)) {
            Entry::Occupied(mut entry) => {
                let previous = *entry.get();
                let total = previous.saturating_add(count);
                entry.insert(total);
                if previous >= self.count_threshold {
                    return;
                }
                total
            }
            Entry::Vacant(entry) => *entry.insert(count),
        };
        if total < self.count_threshold {
            return;
        }

        let len = self.string_strategy.len(&key) as i64;
        self.max_length = self.max_length.max(len);
        if self.max_dictionary_edit_distance == 0 {
            return;
        }

        let prefix = self
            .string_strategy
            .slice(&key, 0, len.min(self.prefix_length) as usize);
        let mut deletes = HashSet::new();
        self.edits(&prefix, self.max_dictionary_edit_distance, &mut deletes);
        for hash in deletes {
            self.deletes
                .entry(hash)
                .or_insert_with(|| Vec::with_capacity(1))
                .push(Arc::clone(&key));
        }
    }

    fn edits(&self, word: &str, remaining: i64, hashes: &mut HashSet<u64>) {
        if !hashes.insert(self.get_string_hash(word)) || remaining == 0 {
            return;
        }
        for i in 0..self.string_strategy.len(word) {
            let delete = self.string_strategy.remove(word, i);
            self.edits(&delete, remaining - 1, hashes);
        }
    }

    fn get_string_hash(&self, s: &str) -> u64 {
        let mut hasher = DefaultHasher::new();
        s.hash(&mut hasher);
        hasher.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::string_strategy::UnicodeStringStrategy;

    fn english() -> &'static SymSpell<UnicodeStringStrategy> {
        static ENGLISH: std::sync::OnceLock<SymSpell<UnicodeStringStrategy>> =
            std::sync::OnceLock::new();
        ENGLISH.get_or_init(|| {
            let mut speller = SymSpell::default();
            assert!(speller.load_dictionary("data/frequency_dictionary_en_82_765.txt", 0, 1, " "));
            speller
        })
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn ascii_strategy_normalizes_dictionary_and_queries() {
        let mut speller = SymSpell::<crate::AsciiStringStrategy>::default();
        speller.load_dictionary_line("café 10", 0, 1, " ");
        assert_eq!(speller.lookup("café", Verbosity::Top, 0)[0].term, "cafe");
        assert_eq!(speller.lookup_compound("café", 0)[0].term, "cafe");
        assert_eq!(
            speller.word_segmentation("cafécafe", 0).segmented_string,
            "cafe cafe"
        );
    }

    #[test]
    fn validates_dictionary_settings_including_defaults() {
        let mut builder = SymSpellBuilder::<UnicodeStringStrategy>::default();
        assert!(builder.prefix_length(2).build().is_err());
        assert!(builder.prefix_length(3).build().is_ok());
        assert!(builder.max_dictionary_edit_distance(-1).build().is_err());
        assert!(
            builder
                .max_dictionary_edit_distance(0)
                .prefix_length(1)
                .build()
                .is_ok()
        );
        assert!(builder.count_threshold(-1).build().is_err());
        assert!(
            SymSpellBuilder::<UnicodeStringStrategy>::default()
                .max_dictionary_edit_distance(7)
                .build()
                .is_err()
        );
    }

    fn dictionary(lines: &[&str]) -> SymSpell<UnicodeStringStrategy> {
        let mut speller = SymSpell::default();
        for line in lines {
            assert!(speller.load_dictionary_line(line, 0, 1, " "));
        }
        speller
    }

    #[test]
    fn threshold_and_duplicate_counts_do_not_duplicate_suggestions() {
        let mut speller = SymSpellBuilder::<UnicodeStringStrategy>::default()
            .count_threshold(2)
            .build()
            .unwrap();
        speller.load_dictionary_line("low 1", 0, 1, " ");
        assert!(speller.lookup("low", Verbosity::Top, 0).is_empty());
        assert!(speller.lookup("low", Verbosity::All, 1).is_empty());
        speller.load_dictionary_line("low 1", 0, 1, " ");
        assert_eq!(speller.lookup("low", Verbosity::Top, 0)[0].count, 2);
        speller.load_dictionary_line("low 1", 0, 1, " ");
        assert_eq!(speller.lookup("low", Verbosity::Top, 0)[0].count, 3);
        assert_eq!(speller.lookup("lo", Verbosity::All, 1)[0].term, "low");
        for line in ["cat 2", "cat 3"] {
            speller.load_dictionary_line(line, 0, 1, " ");
        }
        let result = speller.lookup("bat", Verbosity::All, 1);
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].count, 5);
        speller.load_dictionary_line("cat 9223372036854775807", 0, 1, " ");
        assert_eq!(speller.lookup("cat", Verbosity::Top, 0)[0].count, i64::MAX);
    }

    #[test]
    fn exact_only_dictionary_needs_no_delete_index() {
        let mut speller = SymSpellBuilder::<UnicodeStringStrategy>::default()
            .max_dictionary_edit_distance(0)
            .build()
            .unwrap();
        speller.load_dictionary_line("word 10", 0, 1, " ");
        assert!(speller.deletes.is_empty());
        assert_eq!(speller.lookup("word", Verbosity::All, 0).len(), 1);
        assert!(speller.lookup("wrod", Verbosity::All, 0).is_empty());
    }

    #[cfg(feature = "serde")]
    #[test]
    fn serialized_dictionary_retains_fuzzy_matches_and_counts() {
        let speller = dictionary(&["café 20", "cake 10"]);
        let json = serde_json::to_string(&speller).unwrap();
        let restored: SymSpell<UnicodeStringStrategy> = serde_json::from_str(&json).unwrap();
        let result = restored.lookup("cafe", Verbosity::Top, 1);
        assert_eq!(result[0].term, "café");
        assert_eq!(result[0].count, 20);
    }

    #[test]
    fn ranks_closest_and_all_by_distance_then_descending_frequency() {
        let speller = dictionary(&["cat 100", "bat 10", "mat 30", "cats 200"]);
        for (verbosity, expected) in [
            (Verbosity::Top, vec!["cat"]),
            (Verbosity::Closest, vec!["cat", "mat", "bat"]),
            (Verbosity::All, vec!["cat", "mat", "bat", "cats"]),
        ] {
            let result = speller.lookup("hat", verbosity, 2);
            assert_eq!(
                result.iter().map(|s| s.term.as_str()).collect::<Vec<_>>(),
                expected
            );
        }
    }

    #[test]
    fn lookup_matches_full_distance_across_prefix_boundary() {
        let mut speller = SymSpellBuilder::<UnicodeStringStrategy>::default()
            .prefix_length(3)
            .build()
            .unwrap();
        let terms = [
            "a",
            "ab",
            "ba",
            "abc",
            "cab",
            "aabb",
            "café",
            "cafe",
            "abcdef",
            "abdcéf",
            "日本語",
        ];
        for (i, term) in terms.iter().enumerate() {
            speller.load_dictionary_line(&format!("{term} {}", i + 1), 0, 1, " ");
        }
        for input in [
            "", "a", "aa", "ca", "abc", "cab", "cfaé", "abdcef", "abéf", "日本",
        ] {
            for limit in 0..=2 {
                let mut expected = terms
                    .iter()
                    .filter_map(|&term| {
                        let d = strsim::damerau_levenshtein(input, term) as i64;
                        (d <= limit).then_some((term, d))
                    })
                    .collect::<Vec<_>>();
                expected.sort_by_key(|&(term, d)| (d, std::cmp::Reverse(speller.words[term])));
                let actual = speller.lookup(input, Verbosity::All, limit);
                assert_eq!(
                    actual
                        .iter()
                        .map(|s| (s.term.as_str(), s.distance))
                        .collect::<Vec<_>>(),
                    expected,
                    "{input} at {limit}"
                );
            }
        }
    }

    #[test]
    fn joins_long_unknown_tokens_without_overflow() {
        let tail = "b".repeat(64);
        let speller = dictionary(&[&format!("abc{tail} 5")]);
        let result = speller.lookup_compound(&format!("abc {tail}"), 2);
        assert_eq!(result[0].term, format!("abc{tail}"));
        assert_eq!(result[0].distance, 1);
    }

    #[test]
    fn breaks_join_ties_by_estimated_frequency() {
        let speller = dictionary(&["in 8469404971", "to 12136980858", "int 54000221"]);
        assert_eq!(speller.lookup_compound("in t", 2)[0].term, "in to");
        assert_eq!(english().lookup_compound("the ory", 2)[0].term, "the or");
        let speller = dictionary(&["in 10", "to 20", "int 5"]);
        assert_eq!(speller.lookup_compound("in t", 2)[0].term, "int");
    }

    #[test]
    fn single_compound_term_preserves_count() {
        let speller = dictionary(&["word 63"]);
        assert_eq!(speller.lookup_compound("word", 2)[0].count, 63);
    }

    #[test]
    fn compound_handles_empty_input_and_saturated_bigram_boosts() {
        let mut speller = dictionary(&["a 9223372036854775807", "b 1"]);
        speller.load_bigram_dictionary_line("a b 10", 0, 2, " ");
        assert_eq!(speller.lookup_compound("ab", 1)[0].count, i64::MAX);
        let empty = speller.lookup_compound("", 1);
        assert_eq!(empty[0].term, "");
        assert_eq!(empty[0].count, 0);
    }

    #[test]
    fn test_lookup_compound_overflow() {
        let edit_distance_max = 2;
        let sym_spell = english();

        let string_causing_overflow = "aaaaaaaaaaaaaaaaaaa";
        // This causes a multiplication overflow in 0.4.0
        let _results = sym_spell.lookup_compound(string_causing_overflow, edit_distance_max);
    }

    #[test]
    fn test_lookup_compound() {
        let edit_distance_max = 2;
        let sym_spell = english();

        let typo = "whereis th elove";
        let correction = "whereas the love";
        let results = sym_spell.lookup_compound(typo, edit_distance_max);
        assert_eq!(1, results.len());
        assert_eq!(correction, results[0].term);
        assert_eq!(2, results[0].distance);
        assert_eq!(64, results[0].count);

        let typo = "the bigjest playrs";
        let correction = "the biggest players";
        let results = sym_spell.lookup_compound(typo, edit_distance_max);
        assert_eq!(1, results.len());
        assert_eq!(correction, results[0].term);
        assert_eq!(2, results[0].distance);
        assert_eq!(34, results[0].count);

        let typo = "Can yu readthis";
        let correction = "can you read this";
        let results = sym_spell.lookup_compound(typo, edit_distance_max);
        assert_eq!(1, results.len());
        assert_eq!(correction, results[0].term);
        assert_eq!(3, results[0].distance);
        assert_eq!(3, results[0].count);

        let typo = "whereis th elove hehad dated forImuch of thepast who couqdn'tread in sixthgrade and ins pired him";
        let correction = "whereas the love head dated for much of the past who couldn't read in sixth grade and inspired him";
        let results = sym_spell.lookup_compound(typo, edit_distance_max);
        assert_eq!(1, results.len());
        assert_eq!(correction, results[0].term);
        assert_eq!(9, results[0].distance);
        assert_eq!(0, results[0].count);

        let typo = "in te dhird qarter oflast jear he hadlearned ofca sekretplan";
        let correction = "in the third quarter of last year he had learned of a secret plan";
        let results = sym_spell.lookup_compound(typo, edit_distance_max);
        assert_eq!(1, results.len());
        assert_eq!(correction, results[0].term);
        assert_eq!(9, results[0].distance);
        assert_eq!(0, results[0].count);

        let typo = "the bigjest playrs in te strogsommer film slatew ith plety of funn";
        let correction = "the biggest players in the strong summer film slate with plenty of fun";
        let results = sym_spell.lookup_compound(typo, edit_distance_max);
        assert_eq!(1, results.len());
        assert_eq!(correction, results[0].term);
        assert_eq!(9, results[0].distance);
        assert_eq!(0, results[0].count);

        let typo = "Can yu readthis messa ge despite thehorible sppelingmsitakes";
        let correction = "can you read this message despite the horrible spelling mistakes";
        let results = sym_spell.lookup_compound(typo, edit_distance_max);
        assert_eq!(1, results.len());
        assert_eq!(correction, results[0].term);
        assert_eq!(10, results[0].distance);
        assert_eq!(0, results[0].count);
    }

    #[test]
    fn test_lookup_compound_with_bigrams() {
        let edit_distance_max = 2;
        let mut sym_spell = SymSpell::<UnicodeStringStrategy>::default();
        assert!(sym_spell.load_dictionary("./data/frequency_dictionary_en_82_765.txt", 0, 1, " "));
        assert!(sym_spell.load_bigram_dictionary(
            "./data/frequency_bigramdictionary_en_243_342.txt",
            0,
            2,
            " ",
        ));
        let typo = "Can yu readthis";
        let correction = "can you read this";
        let results = sym_spell.lookup_compound(typo, edit_distance_max);
        assert_eq!(1, results.len());
        assert_eq!(correction, results[0].term);
        assert_eq!(3, results[0].distance);
        assert_eq!(1366, results[0].count);
    }

    #[test]
    fn test_lookup_top() {
        let sym_spell = english();

        let results = sym_spell.lookup("roket", Verbosity::Top, 2);
        assert_eq!(1, results.len());
        assert_eq!("rocket", results[0].term);

        // exact match
        let results = sym_spell.lookup("rocket", Verbosity::Top, 2);
        assert_eq!(1, results.len());
        assert_eq!("rocket", results[0].term);
        assert_eq!(0, results[0].distance);
    }

    #[test]
    fn test_lookup_all() {
        let sym_spell = english();

        let results = sym_spell.lookup("roket", Verbosity::All, 2);
        assert!(results.len() > 1);
        assert!(results.iter().any(|s| s.term == "rocket"));
        // all results should be within edit distance 2
        assert!(results.iter().all(|s| s.distance <= 2));
    }

    #[test]
    fn test_lookup_closest() {
        let sym_spell = english();

        let results = sym_spell.lookup("roket", Verbosity::Closest, 2);
        assert!(!results.is_empty());
        let min_distance = results[0].distance;
        // all results should have the same (minimum) distance
        assert!(results.iter().all(|s| s.distance == min_distance));
    }

    #[test]
    fn test_lookup_no_match() {
        let sym_spell = english();

        let results = sym_spell.lookup("xzxzxzxz", Verbosity::Top, 2);
        assert!(results.is_empty());
    }

    #[test]
    fn test_lookup_empty_input() {
        let sym_spell = english();

        // empty input with edit distance 2 matches short words (e.g. "a", "i")
        let results = sym_spell.lookup("", Verbosity::Top, 2);
        assert!(!results.is_empty());
        assert!(results[0].distance <= 2);

        // empty input with edit distance 0 matches nothing
        let results = sym_spell.lookup("", Verbosity::Top, 0);
        assert!(results.is_empty());
    }

    #[test]
    fn rejects_missing_or_invalid_dictionary_columns() {
        let mut speller = SymSpell::<UnicodeStringStrategy>::default();
        for (line, term, count) in [
            ("word", 0, 1),
            ("word -1", 0, 1),
            ("word 1", -1, 1),
            ("word 1", 0, 2),
            ("word 1", 2, 1),
            (" 1", 0, 1),
        ] {
            assert!(!speller.load_dictionary_line(line, term, count, " "));
        }
        for (line, term, count) in [
            ("a b", 0, 2),
            ("a 1", 0, 1),
            ("a b 1", 2, 2),
            ("a b 1", 0, -1),
            ("a b 1", i64::MAX, 2),
            ("a  1", 0, 2),
        ] {
            assert!(!speller.load_bigram_dictionary_line(line, term, count, " "));
        }
        assert!(speller.words.is_empty());
        assert!(speller.bigrams.is_empty());
    }

    #[test]
    fn loads_custom_columns_and_separators() {
        let mut speller = SymSpell::<UnicodeStringStrategy>::default();
        assert!(speller.load_dictionary_line("5|café", 1, 0, "|"));
        assert!(speller.load_bigram_dictionary_line("7 café noir", 1, 0, " "));
        assert!(speller.load_bigram_dictionary_line("café crème\t9", 0, 1, "\t"));
        assert_eq!(speller.words["café"], 5);
        assert_eq!(speller.bigrams["café noir"], 7);
        assert_eq!(speller.bigrams["café crème"], 9);
    }

    #[test]
    fn dictionary_read_errors_return_false() {
        let mut speller = SymSpell::<UnicodeStringStrategy>::default();
        assert!(!speller.load_dictionary("data", 0, 1, " "));
        assert!(!speller.load_bigram_dictionary("data", 0, 2, " "));
    }

    #[test]
    fn test_load_dictionary_missing_file() {
        let mut sym_spell = SymSpell::<UnicodeStringStrategy>::default();
        let result = sym_spell.load_dictionary("nonexistent_file.txt", 0, 1, " ");
        assert!(!result);
    }

    #[test]
    fn test_load_dictionary_line_bad_count() {
        let mut sym_spell = SymSpell::<UnicodeStringStrategy>::default();
        let result = sym_spell.load_dictionary_line("word notanumber", 0, 1, " ");
        assert!(!result);
    }

    #[test]
    fn test_load_bigram_dictionary_missing_file() {
        let mut sym_spell = SymSpell::<UnicodeStringStrategy>::default();
        let result = sym_spell.load_bigram_dictionary("nonexistent_file.txt", 0, 2, " ");
        assert!(!result);
    }

    #[test]
    fn test_load_bigram_dictionary_line_bad_count() {
        let mut sym_spell = SymSpell::<UnicodeStringStrategy>::default();
        let result = sym_spell.load_bigram_dictionary_line("hello world notanumber", 0, 2, " ");
        assert!(!result);
    }

    #[test]
    fn segmentation_corrects_typos_and_counts_spaces() {
        let speller = dictionary(&["hello 100", "world 80"]);
        for (input, distance) in [
            ("helloworld", 1),
            ("hellowrold", 2),
            ("helllo world", 1),
            ("hello world", 0),
        ] {
            let result = speller.word_segmentation(input, 1);
            assert_eq!(result.segmented_string, "hello world", "{input}");
            assert_eq!(result.distance_sum, distance, "{input}");
        }
        let result = speller.word_segmentation("wrold", 0);
        assert_eq!(result.segmented_string, "wrold");
        assert_eq!(result.distance_sum, 5);
    }

    #[test]
    fn segmentation_handles_empty_inputs_and_unicode() {
        let speller = dictionary(&["café 20", "日本 10"]);
        for input in ["", "  "] {
            let result = speller.word_segmentation(input, 2);
            assert_eq!(result.segmented_string, "");
            assert_eq!(result.distance_sum, 0);
            assert_eq!(result.prob_log_sum, 0.0);
        }
        let result = speller.word_segmentation("cafe日本", 1);
        assert_eq!(result.segmented_string, "café 日本");
        assert_eq!(result.distance_sum, 2);
        for input in ["é", "🦊"] {
            let result = speller.word_segmentation(input, 0);
            assert_eq!(result.distance_sum, 1);
            assert_eq!(result.segmented_string, input);
        }
        let result = dictionary(&[]).word_segmentation("日本", 1);
        assert_eq!(result.segmented_string, "日本");
        assert_eq!(result.distance_sum, 2);
    }

    #[test]
    fn test_word_segmentation() {
        let edit_distance_max = 2;
        let sym_spell = english();

        let typo = "thequickbrownfoxjumpsoverthelazydog";
        let correction = "the quick brown fox jumps over the lazy dog";
        let result = sym_spell.word_segmentation(typo, edit_distance_max);
        assert_eq!(correction, result.segmented_string);

        let typo = "itwasabrightcolddayinaprilandtheclockswerestrikingthirteen";
        let correction = "it was a bright cold day in april and the clocks were striking thirteen";
        let result = sym_spell.word_segmentation(typo, edit_distance_max);
        assert_eq!(correction, result.segmented_string);

        let typo =
            "itwasthebestoftimesitwastheworstoftimesitwastheageofwisdomitwastheageoffoolishness";
        let correction = "it was the best of times it was the worst of times it was the age of wisdom it was the age of foolishness";
        let result = sym_spell.word_segmentation(typo, edit_distance_max);
        assert_eq!(correction, result.segmented_string);
    }
}
