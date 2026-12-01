//! probe
use mq_check::TypeChecker;
use mq_hir::Hir;
#[test]
fn probe() {
    for code in [
        r#"let u = map([9, 0], fn(n): n + 1;) | join(u, to_bytes(","))"#,
        r#"let u = if (true): map([9, 0], fn(n): n + 1;) else: [to_bytes("a")]; | join(u, to_bytes(","))"#,
        r#"let x = if (true): map([9, 0], fn(n): n + 1;) elif (true): [to_bytes("a")] else: true; | if (is_bool(x)): 0 else: join(x, to_bytes(","))"#,
        r#"let u = map([9, 0], fn(n): n + 1;) | join(u, ",")"#,
        r#"let u = map([to_bytes("a")], fn(n): n;) | join(u, to_bytes(","))"#,
    ] {
        let mut hir = Hir::default();
        hir.builtin.disabled = true;
        hir.add_code(None, code);
        let mut tc = TypeChecker::new();
        let errors = tc.check(&hir);
        println!("{code}\n  => {} errors", errors.len());
        for e in &errors {
            println!("    ERR {e}");
        }
        for (id, sym) in hir.symbols().filter(|_| false) {
            if matches!(sym.value.as_deref(), Some("u" | "n" | "map" | "+" | "m") | None) {
                println!(
                    "    {:?} {:?} {:?}",
                    sym.kind,
                    sym.value,
                    tc.symbol_type(id).map(|s| &s.ty)
                );
            }
        }
    }
}
