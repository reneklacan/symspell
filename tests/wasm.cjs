const assert = require('node:assert/strict');
const { SymSpell } = require('../pkg');

const speller = new SymSpell({ max_edit_distance: 2, prefix_length: 7, count_threshold: 1 });
const columns = { term_index: 0, count_index: 1, separator: ' ' };
speller.load_dictionary(Buffer.from('the 23135851162\nworld 100'), columns);
assert.equal(speller.lookup('the', 0, 0)[0].count, 23135851162);
assert.equal(speller.lookup_compound('the', 1)[0].count, 23135851162);
assert.equal(speller.word_segmentation('thewrold', 1).segmented_string, 'the world');
assert.throws(() => speller.lookup('the', 0, 3), /max_edit_distance/);
assert.throws(() => speller.load_dictionary(Buffer.from('bad'), columns), /line 1/);
