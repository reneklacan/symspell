use std::cmp;
use std::collections::HashMap;
use std::collections::HashSet;
use std::collections::hash_map::DefaultHasher;
use std::fs::File;
use std::hash::{Hash, Hasher};
use std::io::{BufRead, BufReader};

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
    deletes: HashMap<u64, Vec<Box<str>>>,
    #[builder(default = "HashMap::new()", setter(skip))]
    words: HashMap<Box<str>, i64>,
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
    /// * `verbosity` - The value controlling the quantity/closeness of the retuned suggestions.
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

        let mut suggestions: Vec<Suggestion> = Vec::new();

        let prep_input = self.string_strategy.prepare(input);
        let input = prep_input.as_str();
        let input_len = self.string_strategy.len(input) as i64;

        if input_len - self.max_dictionary_edit_distance > self.max_length {
            return suggestions;
        }

        let mut hashset1: HashSet<String> = HashSet::new();
        let mut hashset2: HashSet<String> = HashSet::new();

        if self.words.contains_key(input) {
            let suggestion_count = self.words[input];
            suggestions.push(Suggestion::new(input, 0, suggestion_count));

            if verbosity != Verbosity::All {
                return suggestions;
            }
        }

        hashset2.insert(input.to_string());

        let mut max_edit_distance2 = max_edit_distance;
        let mut candidate_pointer = 0;
        let mut candidates = Vec::new();

        let mut input_prefix_len = input_len;

        if input_prefix_len > self.prefix_length {
            input_prefix_len = self.prefix_length;
            candidates.push(
                self.string_strategy
                    .slice(input, 0, input_prefix_len as usize),
            );
        } else {
            candidates.push(input.to_string());
        }

        while candidate_pointer < candidates.len() {
            let candidate = candidates[candidate_pointer].clone();
            candidate_pointer += 1;
            let candidate_len = self.string_strategy.len(&candidate) as i64;
            let length_diff = input_prefix_len - candidate_len;

            if length_diff > max_edit_distance2 {
                if verbosity == Verbosity::All {
                    continue;
                }
                break;
            }

            if let Some(dict_suggestions) = self.deletes.get(&self.get_string_hash(&candidate)) {
                for suggestion in dict_suggestions {
                    let suggestion_len = self.string_strategy.len(suggestion) as i64;

                    if suggestion.as_ref() == input {
                        continue;
                    }

                    if (suggestion_len - input_len).abs() > max_edit_distance2
                        || suggestion_len < candidate_len
                        || (suggestion_len == candidate_len
                            && suggestion.as_ref() != candidate.as_str())
                    {
                        continue;
                    }

                    let sugg_prefix_len = cmp::min(suggestion_len, self.prefix_length);

                    if sugg_prefix_len > input_prefix_len
                        && sugg_prefix_len - candidate_len > max_edit_distance2
                    {
                        continue;
                    }

                    let distance;

                    if candidate_len == 0 {
                        distance = cmp::max(input_len, suggestion_len);

                        if distance > max_edit_distance2 || hashset2.contains(suggestion.as_ref()) {
                            continue;
                        }
                        hashset2.insert(suggestion.to_string());
                    } else if suggestion_len == 1 {
                        distance = if !input.contains(&self.string_strategy.slice(suggestion, 0, 1))
                        {
                            input_len
                        } else {
                            input_len - 1
                        };

                        if distance > max_edit_distance2 || hashset2.contains(suggestion.as_ref()) {
                            continue;
                        }

                        hashset2.insert(suggestion.to_string());
                    } else if self.has_different_suffix(
                        max_edit_distance,
                        input,
                        input_len,
                        candidate_len,
                        suggestion,
                        suggestion_len,
                    ) {
                        continue;
                    } else {
                        if verbosity != Verbosity::All
                            && !self.delete_in_suggestion_prefix(
                                &candidate,
                                candidate_len,
                                suggestion,
                                suggestion_len,
                            )
                        {
                            continue;
                        }

                        if hashset2.contains(suggestion.as_ref()) {
                            continue;
                        }
                        hashset2.insert(suggestion.to_string());

                        distance = edit_distance::distance(input, suggestion, max_edit_distance2);

                        if distance < 0 {
                            continue;
                        }
                    }

                    if distance <= max_edit_distance2 {
                        let suggestion_count = self.words[suggestion];
                        let si = Suggestion::new(suggestion.as_ref(), distance, suggestion_count);

                        if !suggestions.is_empty() {
                            match verbosity {
                                Verbosity::Closest => {
                                    if distance < max_edit_distance2 {
                                        suggestions.clear();
                                    }
                                }
                                Verbosity::Top => {
                                    if distance < max_edit_distance2
                                        || suggestion_count > suggestions[0].count
                                    {
                                        max_edit_distance2 = distance;
                                        suggestions[0] = si;
                                    }
                                    continue;
                                }
                                _ => (),
                            }
                        }

                        if verbosity != Verbosity::All {
                            max_edit_distance2 = distance;
                        }

                        suggestions.push(si);
                    }
                }
            }

            if length_diff < max_edit_distance && candidate_len <= self.prefix_length {
                if verbosity != Verbosity::All && length_diff >= max_edit_distance2 {
                    continue;
                }

                for i in 0..candidate_len {
                    let delete = self.string_strategy.remove(&candidate, i as usize);

                    if !hashset1.contains(&delete) {
                        hashset1.insert(delete.clone());
                        candidates.push(delete);
                    }
                }
            }
        }

        if suggestions.len() > 1 {
            suggestions.sort();
        }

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

    /// Divides a string into words by inserting missing spaces at the appropriate positions
    ///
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
        let input = self.string_strategy.prepare(input);
        let asize = self.string_strategy.len(&input);

        let mut ci: usize = 0;
        let mut compositions: Vec<Composition> = vec![Composition::empty(); asize];

        for j in 0..asize {
            let imax = cmp::min(asize - j, self.max_length as usize);
            for i in 1..=imax {
                let mut part = self.string_strategy.slice(&input, j, j + i);

                let mut sep_len = 0;
                let mut top_ed: i64 = 0;

                let first_char = self.string_strategy.at(&part, 0).unwrap();
                if first_char.is_whitespace() {
                    part = self.string_strategy.remove(&part, 0);
                } else {
                    sep_len = 1;
                }

                top_ed += part.len() as i64;

                part = part.replace(" ", "");

                top_ed -= part.len() as i64;

                let results = self.lookup(&part, Verbosity::Top, max_edit_distance);

                let top_prob_log = if !results.is_empty() && results[0].distance == 0 {
                    (results[0].count as f64 / self.corpus_word_count as f64).log10()
                } else {
                    top_ed += part.len() as i64;
                    (10.0 / (self.corpus_word_count as f64 * 10.0f64.powf(part.len() as f64)))
                        .log10()
                };

                let di = (i + ci) % asize;
                // set values in first loop
                if j == 0 {
                    compositions[i - 1] = Composition {
                        segmented_string: part.to_owned(),
                        distance_sum: top_ed,
                        prob_log_sum: top_prob_log,
                    };
                } else if i as i64 == self.max_length
                    || (((compositions[ci].distance_sum + top_ed == compositions[di].distance_sum)
                        || (compositions[ci].distance_sum + sep_len + top_ed
                            == compositions[di].distance_sum))
                        && (compositions[di].prob_log_sum
                            < compositions[ci].prob_log_sum + top_prob_log))
                    || (compositions[ci].distance_sum + sep_len + top_ed
                        < compositions[di].distance_sum)
                {
                    compositions[di] = Composition {
                        segmented_string: format!("{} {}", compositions[ci].segmented_string, part),
                        distance_sum: compositions[ci].distance_sum + sep_len + top_ed,
                        prob_log_sum: compositions[ci].prob_log_sum + top_prob_log,
                    };
                }
            }
            if j != 0 {
                ci += 1;
            }
            ci = if ci == asize { 0 } else { ci };
        }
        compositions[ci].to_owned()
    }

    fn delete_in_suggestion_prefix(
        &self,
        delete: &str,
        delete_len: i64,
        suggestion: &str,
        suggestion_len: i64,
    ) -> bool {
        if delete_len == 0 {
            return true;
        }
        let suggestion_len = if self.prefix_length < suggestion_len {
            self.prefix_length
        } else {
            suggestion_len
        };
        let mut j = 0;
        for i in 0..delete_len {
            let del_char = self.string_strategy.at(delete, i as isize).unwrap();
            while j < suggestion_len
                && del_char != self.string_strategy.at(suggestion, j as isize).unwrap()
            {
                j += 1;
            }

            if j == suggestion_len {
                return false;
            }
        }
        true
    }

    fn create_dictionary_entry<K>(&mut self, key: K, count: i64) -> bool
    where
        K: Clone + AsRef<str> + Into<String>,
    {
        if count < self.count_threshold {
            return false;
        }

        let key_clone = key.clone().into().into_boxed_str();

        match self.words.get(key.as_ref()) {
            Some(i) => {
                let updated_count = if i64::MAX - i > count {
                    i + count
                } else {
                    i64::MAX
                };
                self.words.insert(key_clone, updated_count);
                return false;
            }
            None => {
                self.words.insert(key_clone, count);
            }
        }

        let key_len = self.string_strategy.len(key.as_ref());

        if key_len as i64 > self.max_length {
            self.max_length = key_len as i64;
        }

        let edits = self.edits_prefix(key.as_ref());

        for delete in edits {
            let delete_hash = self.get_string_hash(&delete);

            self.deletes
                .entry(delete_hash)
                .and_modify(|e| e.push(key.clone().into().into_boxed_str()))
                .or_insert_with(|| vec![key.clone().into().into_boxed_str()]);
        }

        true
    }

    fn edits_prefix(&self, key: &str) -> HashSet<String> {
        let mut hash_set = HashSet::new();

        let key_len = self.string_strategy.len(key) as i64;

        if key_len <= self.max_dictionary_edit_distance {
            hash_set.insert("".to_string());
        }

        if key_len > self.prefix_length {
            let shortened_key = self
                .string_strategy
                .slice(key, 0, self.prefix_length as usize);
            hash_set.insert(shortened_key.clone());
            self.edits(&shortened_key, 0, &mut hash_set);
        } else {
            hash_set.insert(key.to_string());
            self.edits(key, 0, &mut hash_set);
        };

        hash_set
    }

    fn edits(&self, word: &str, edit_distance: i64, delete_words: &mut HashSet<String>) {
        let edit_distance = edit_distance + 1;
        let word_len = self.string_strategy.len(word);

        if word_len > 1 {
            for i in 0..word_len {
                let delete = self.string_strategy.remove(word, i);

                if !delete_words.contains(&delete) {
                    delete_words.insert(delete.clone());

                    if edit_distance < self.max_dictionary_edit_distance {
                        self.edits(&delete, edit_distance, delete_words);
                    }
                }
            }
        }
    }

    fn has_different_suffix(
        &self,
        max_edit_distance: i64,
        input: &str,
        input_len: i64,
        candidate_len: i64,
        suggestion: &str,
        suggestion_len: i64,
    ) -> bool {
        // handles the shortcircuit of min_distance
        // assignment when first boolean expression
        // evaluates to false
        let min = if self.prefix_length - max_edit_distance == candidate_len {
            cmp::min(input_len, suggestion_len) - self.prefix_length
        } else {
            0
        };

        (self.prefix_length - max_edit_distance == candidate_len)
            && (((min - self.prefix_length) > 1)
                && (self
                    .string_strategy
                    .suffix(input, (input_len + 1 - min) as usize)
                    != self
                        .string_strategy
                        .suffix(suggestion, (suggestion_len + 1 - min) as usize)))
            || ((min > 0)
                && (self.string_strategy.at(input, (input_len - min) as isize)
                    != self
                        .string_strategy
                        .at(suggestion, (suggestion_len - min) as isize))
                && ((self
                    .string_strategy
                    .at(input, (input_len - min - 1) as isize)
                    != self
                        .string_strategy
                        .at(suggestion, (suggestion_len - min) as isize))
                    || (self.string_strategy.at(input, (input_len - min) as isize)
                        != self
                            .string_strategy
                            .at(suggestion, (suggestion_len - min - 1) as isize))))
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
        let mut sym_spell = SymSpell::<UnicodeStringStrategy>::default();
        sym_spell.load_dictionary("./data/frequency_dictionary_en_82_765.txt", 0, 1, " ");

        let string_causing_overflow = "aaaaaaaaaaaaaaaaaaa";
        // This causes a multiplication overflow in 0.4.0
        let _results = sym_spell.lookup_compound(string_causing_overflow, edit_distance_max);
    }

    #[test]
    fn test_lookup_compound() {
        let edit_distance_max = 2;
        let mut sym_spell = SymSpell::<UnicodeStringStrategy>::default();
        sym_spell.load_dictionary("./data/frequency_dictionary_en_82_765.txt", 0, 1, " ");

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
        sym_spell.load_dictionary("./data/frequency_dictionary_en_82_765.txt", 0, 1, " ");
        sym_spell.load_bigram_dictionary(
            "./data/frequency_bigramdictionary_en_243_342.txt",
            0,
            2,
            " ",
        );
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
        let mut sym_spell = SymSpell::<UnicodeStringStrategy>::default();
        sym_spell.load_dictionary("./data/frequency_dictionary_en_82_765.txt", 0, 1, " ");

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
        let mut sym_spell = SymSpell::<UnicodeStringStrategy>::default();
        sym_spell.load_dictionary("./data/frequency_dictionary_en_82_765.txt", 0, 1, " ");

        let results = sym_spell.lookup("roket", Verbosity::All, 2);
        assert!(results.len() > 1);
        assert!(results.iter().any(|s| s.term == "rocket"));
        // all results should be within edit distance 2
        assert!(results.iter().all(|s| s.distance <= 2));
    }

    #[test]
    fn test_lookup_closest() {
        let mut sym_spell = SymSpell::<UnicodeStringStrategy>::default();
        sym_spell.load_dictionary("./data/frequency_dictionary_en_82_765.txt", 0, 1, " ");

        let results = sym_spell.lookup("roket", Verbosity::Closest, 2);
        assert!(!results.is_empty());
        let min_distance = results[0].distance;
        // all results should have the same (minimum) distance
        assert!(results.iter().all(|s| s.distance == min_distance));
    }

    #[test]
    fn test_lookup_no_match() {
        let mut sym_spell = SymSpell::<UnicodeStringStrategy>::default();
        sym_spell.load_dictionary("./data/frequency_dictionary_en_82_765.txt", 0, 1, " ");

        let results = sym_spell.lookup("xzxzxzxz", Verbosity::Top, 2);
        assert!(results.is_empty());
    }

    #[test]
    fn test_lookup_empty_input() {
        let mut sym_spell = SymSpell::<UnicodeStringStrategy>::default();
        sym_spell.load_dictionary("./data/frequency_dictionary_en_82_765.txt", 0, 1, " ");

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
    fn test_word_segmentation() {
        let edit_distance_max = 2;
        let mut sym_spell = SymSpell::<UnicodeStringStrategy>::default();
        sym_spell.load_dictionary("./data/frequency_dictionary_en_82_765.txt", 0, 1, " ");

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
