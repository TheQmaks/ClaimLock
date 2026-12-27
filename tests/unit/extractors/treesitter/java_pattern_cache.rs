use std::sync::Arc;

use super::{JavaPatList, JavaPatternBindings, JavaPatternCache};
use crate::extractors::languages::{LanguageId, parse_source};
use crate::extractors::treesitter::cache::ExtractionBudget;

#[test]
fn test_java_pat_list_concat_visits_in_order_and_interns_once() {
    // Arrange
    let src = "class A {}";
    let tree = parse_source(LanguageId::Java, src).unwrap();
    let mut budget = ExtractionBudget::for_node(tree.root_node());
    let left = JavaPatList::from_vec(vec!["a", "b"], &mut budget, "A").unwrap();
    let right = JavaPatList::from_vec(vec!["c"], &mut budget, "A").unwrap();
    let empty = JavaPatList::from_vec(Vec::new(), &mut budget, "A").unwrap();

    // Act
    let merged = JavaPatList::concat(&left, &right, &mut budget, "A").unwrap();
    let merged_empty = JavaPatList::concat(&merged, &empty, &mut budget, "A").unwrap();
    let mut visited = Vec::new();
    merged_empty.visit_each(|n| visited.push(n));

    let mut cache = JavaPatternCache::new();
    cache.insert(
        42,
        JavaPatternBindings {
            when_true: merged_empty,
            when_false: empty,
        },
    );
    let a1 = cache.intern("alpha", &mut budget, "A").unwrap();
    let a2 = cache.intern("alpha", &mut budget, "A").unwrap();

    // Assert
    assert_eq!(visited, vec!["a", "b", "c"]);
    assert_eq!(cache.get_lens(42), (3, 0));
    assert!(cache.get_list(42, true).is_some());
    assert!(cache.get_list(42, false).is_none());
    assert!(Arc::ptr_eq(&a1, &a2));

    assert_eq!(cache.get_abrupt(99), None);
    cache.insert_abrupt(99, true, &mut budget, "A").unwrap();
    cache.insert_abrupt(99, false, &mut budget, "A").unwrap();
    assert_eq!(cache.get_abrupt(99), Some(true));
}
