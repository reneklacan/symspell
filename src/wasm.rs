use crate::string_strategy::UnicodeStringStrategy;
use crate::symspell::{SymSpell, SymSpellBuilder, Verbosity};
use std::str;
use wasm_bindgen::prelude::*;

fn js_suggestions(suggestions: &[crate::Suggestion]) -> Result<Vec<JsValue>, JsValue> {
    suggestions
        .iter()
        .map(|s| serde_wasm_bindgen::to_value(s).map_err(Into::into))
        .collect()
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct InitParams {
    max_edit_distance: i32,
    prefix_length: i32,
    count_threshold: i32,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct DictParams {
    term_index: i32,
    count_index: i32,
    separator: String,
}

fn load_lines(
    input: &[u8],
    args: &JsValue,
    mut load: impl FnMut(&str, i64, i64, &str) -> bool,
) -> Result<(), JsValue> {
    let params: DictParams = serde_wasm_bindgen::from_value(args.clone())
        .map_err(|_| JsValue::from("Unable to parse arguments"))?;
    let corpus = str::from_utf8(input).map_err(|_| JsValue::from("Invalid UTF-8"))?;
    for (i, line) in corpus.lines().enumerate() {
        if !line.trim().is_empty()
            && !load(
                line,
                params.term_index.into(),
                params.count_index.into(),
                &params.separator,
            )
        {
            return Err(JsValue::from(format!(
                "Invalid dictionary entry on line {}",
                i + 1
            )));
        }
    }
    Ok(())
}

#[wasm_bindgen(js_name = SymSpell)]
pub struct JSSymSpell {
    symspell: SymSpell<UnicodeStringStrategy>,
}

#[wasm_bindgen(js_class = SymSpell)]
impl JSSymSpell {
    #[wasm_bindgen(constructor)]
    pub fn new(parameters: &JsValue) -> Result<JSSymSpell, JsValue> {
        let params: InitParams = serde_wasm_bindgen::from_value(parameters.clone())
            .map_err(|_| JsValue::from("Unable to parse arguments"))?;

        let symspell = SymSpellBuilder::default()
            .max_dictionary_edit_distance(params.max_edit_distance as i64)
            .prefix_length(params.prefix_length as i64)
            .count_threshold(params.count_threshold as i64)
            .build()
            .map_err(|e| JsValue::from(e.to_string()))?;

        Ok(JSSymSpell { symspell })
    }

    pub fn load_dictionary(&mut self, input: &[u8], args: &JsValue) -> Result<(), JsValue> {
        load_lines(input, args, |line, term, count, sep| {
            self.symspell.load_dictionary_line(line, term, count, sep)
        })
    }

    pub fn load_bigram_dictionary(&mut self, input: &[u8], args: &JsValue) -> Result<(), JsValue> {
        load_lines(input, args, |line, term, count, sep| {
            self.symspell
                .load_bigram_dictionary_line(line, term, count, sep)
        })
    }

    pub fn lookup_compound(
        &self,
        input: &str,
        edit_distance: i32,
    ) -> Result<Vec<JsValue>, JsValue> {
        self.symspell.check_distance(edit_distance.into())?;
        let res = self.symspell.lookup_compound(input, edit_distance as i64);
        js_suggestions(&res)
    }

    pub fn lookup(
        &self,
        input: &str,
        verbosity: i8,
        max_edit_distance: i32,
    ) -> Result<Vec<JsValue>, JsValue> {
        self.symspell.check_distance(max_edit_distance.into())?;
        let sym_verbosity = match verbosity {
            0 => Verbosity::Top,
            1 => Verbosity::All,
            2 => Verbosity::Closest,
            _ => return Err(JsValue::from("Verbosity must be between 0 and 2")),
        };

        let res = self
            .symspell
            .lookup(input, sym_verbosity, max_edit_distance as i64);

        js_suggestions(&res)
    }

    pub fn word_segmentation(
        &self,
        input: &str,
        max_edit_distance: i32,
    ) -> Result<JsValue, JsValue> {
        self.symspell.check_distance(max_edit_distance.into())?;
        let seg = self
            .symspell
            .word_segmentation(input, max_edit_distance as i64);
        serde_wasm_bindgen::to_value(&seg).map_err(Into::into)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wasm_bindgen_test::*;

    wasm_bindgen_test_configure!(run_in_browser);

    #[wasm_bindgen_test]
    fn invalid_arguments_return_errors() {
        let mut speller = JSSymSpell {
            symspell: SymSpell::default(),
        };
        for d in [-1, 3] {
            assert!(speller.lookup("cat", 0, d).is_err());
            assert!(speller.lookup_compound("cat", d).is_err());
            assert!(speller.word_segmentation("cat", d).is_err());
        }
        assert!(speller.lookup("cat", 3, 0).is_err());
        let args = serde_wasm_bindgen::to_value(&DictParams {
            term_index: 0,
            count_index: 1,
            separator: " ".into(),
        })
        .unwrap();
        assert!(speller.load_dictionary(b"cat bad", &args).is_err());
        assert!(speller.load_bigram_dictionary(b"cat", &args).is_err());
        assert!(speller.load_dictionary(&[0xff], &args).is_err());
    }

    #[wasm_bindgen_test]
    fn large_counts_are_returned_as_javascript_numbers() {
        let mut speller = JSSymSpell {
            symspell: SymSpell::default(),
        };
        speller
            .symspell
            .load_dictionary_line("the 23135851162", 0, 1, " ");
        for result in [
            speller.lookup("the", 0, 1).unwrap(),
            speller.lookup_compound("the", 1).unwrap(),
        ] {
            let suggestion: crate::Suggestion =
                serde_wasm_bindgen::from_value(result[0].clone()).unwrap();
            assert_eq!(suggestion.count, 23_135_851_162);
        }
        speller
            .symspell
            .load_dictionary_line("huge 9007199254740992", 0, 1, " ");
        assert!(speller.lookup("huge", 0, 1).is_err());
    }

    #[wasm_bindgen_test]
    fn test_sentence() {
        let init_args = InitParams {
            max_edit_distance: 2,
            prefix_length: 7,
            count_threshold: 1,
        };
        let mut speller =
            JSSymSpell::new(&serde_wasm_bindgen::to_value(&init_args).unwrap()).unwrap();
        let dict = "where 360468339\ninfo 352363058".as_bytes();
        let dict_args = DictParams {
            term_index: 0,
            count_index: 1,
            separator: String::from(" "),
        };
        speller
            .load_dictionary(dict, &serde_wasm_bindgen::to_value(&dict_args).unwrap())
            .unwrap();

        let bigram_dict = "this is 1111\nwhere is 1234".as_bytes();
        let bigram_dict_args = DictParams {
            term_index: 0,
            count_index: 2,
            separator: String::from(" "),
        };
        speller
            .load_bigram_dictionary(
                bigram_dict,
                &serde_wasm_bindgen::to_value(&bigram_dict_args).unwrap(),
            )
            .unwrap();
        let sentence = "wher";
        let expected = "where";
        let result: crate::Suggestion = serde_wasm_bindgen::from_value(
            speller.lookup_compound(sentence, 1).unwrap()[0].clone(),
        )
        .unwrap();
        assert_eq!(result.term, expected);

        let sentence = "wherinfo";
        let expected = "where info";
        let result: crate::composition::Composition =
            serde_wasm_bindgen::from_value(speller.word_segmentation(sentence, 2).unwrap())
                .unwrap();
        assert_eq!(result.segmented_string, expected);
        assert_eq!(result.distance_sum, 2);
    }
}
