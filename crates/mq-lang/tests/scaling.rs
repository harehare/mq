//! Guards against operations that are linear in the input size becoming quadratic.
//!
//! Timing based, so ignored by default. Run with `just test-scaling`.

use std::time::{Duration, Instant};

use mq_lang::{DefaultEngine, null_input};
use rstest::rstest;

const SMALL: usize = 10_000;
const FACTOR: usize = 8;
/// Linear code takes about `FACTOR` times as long on the larger input and quadratic code about
/// `FACTOR * FACTOR` times, so this leaves room for noise on both sides.
const MAX_RATIO: f64 = 24.0;
/// Shorter runs are dominated by noise, so ratios are taken against at least this.
const MIN_BASELINE: Duration = Duration::from_millis(1);

/// The fastest of three runs of `query` with `N` replaced by `n`.
fn time(query: &str, n: usize) -> Duration {
    let mut engine = DefaultEngine::default();
    engine.load_builtin_module();
    let code = query.replace('N', &n.to_string());

    (0..3)
        .map(|_| {
            let start = Instant::now();
            engine.eval(&code, null_input().into_iter()).unwrap();
            start.elapsed()
        })
        .min()
        .unwrap()
}

#[rstest]
#[case::string_len(
    r#"var s = "" | var i = 0 | while (i < N): s += "é" | i += 1; | var n = 0 | while (n < len(s)): n += 1; | n"#
)]
#[case::string_ngram(r#"len(ngram(join(map(range(1, N), fn(i): "word";), " "), 2))"#)]
#[case::string_append(r#"var s = "" | var i = 0 | while (i < N): s += "a" | i += 1; | len(s)"#)]
#[case::string_chain_append(r#"var s = "" | var i = 0 | while (i < N): s = s + "a" + "," | i += 1; | len(s)"#)]
#[case::array_append(r#"var a = [] | var i = 0 | while (i < N): a += [i] | i += 1; | len(a)"#)]
#[case::array_chain_append(r#"var a = [] | var i = 0 | while (i < N): a = a + [i] + [i] | i += 1; | len(a)"#)]
#[case::array_index_assign(r#"var a = range(1, N) | var i = 0 | while (i < N): a[i] = i | i += 1; | len(a)"#)]
#[case::dict_insert(r#"var d = dict() | var i = 0 | while (i < N): d[to_string(i)] = i | i += 1; | len(d)"#)]
#[case::sort(r#"len(sort(map(range(1, N), fn(i): (i * 7919) % N;)))"#)]
#[case::uniq(r#"len(uniq(range(1, N)))"#)]
#[case::group_by(r#"len(group_by(range(1, N), fn(x): x % 100;))"#)]
#[case::union(r#"let a = range(1, N) | len(union(a, a))"#)]
#[case::split_join(r#"len(split(join(map(range(1, N), fn(i): "w";), " "), " "))"#)]
#[ignore = "timing based, run with `just test-scaling`"]
fn scales_linearly(#[case] query: &str) {
    let small = time(query, SMALL).max(MIN_BASELINE);
    let large = time(query, SMALL * FACTOR);
    let ratio = large.as_secs_f64() / small.as_secs_f64();

    assert!(
        ratio < MAX_RATIO,
        "{FACTOR}x the input took {ratio:.1}x as long ({small:?} -> {large:?}): {query}"
    );
}
