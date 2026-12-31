//! Test-only helpers shared by the labels' tests: the exact-label rule the
//! enum label tables are held to. One copy for the module and the role pages, so the
//! rule stays in one place. Test-only by design: the module compiles under `cfg(test)`
//! only.

/// The exact label of every value of one enum: the
/// table pins each variant's words, the rules across them stay — none
/// holds `_`, none repeats — and the enum's own `ALL` keeps the table whole:
/// a variant without a row fails the count, a row without a variant fails
/// the membership.
pub fn labels_hold<T: Copy + Eq + std::fmt::Debug>(
    all: &[T],
    pairs: &[(T, &'static str)],
    label: impl Fn(T) -> &'static str,
) {
    let mut seen: Vec<&str> = Vec::new();
    for (value, expected) in pairs {
        assert!(all.contains(value), "{value:?} is no longer a variant");
        assert_eq!(label(*value), *expected, "{value:?}");
        assert!(!expected.contains('_'), "{value:?}: {expected}");
        assert!(!seen.contains(expected), "repeated: {expected}");
        seen.push(expected);
    }
    assert_eq!(seen.len(), pairs.len());
    assert_eq!(all.len(), pairs.len(), "a variant has no exact label");
}
