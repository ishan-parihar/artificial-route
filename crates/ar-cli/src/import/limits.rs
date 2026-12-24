//! The one renderer for the config's `limits:` section.
//!
//! One reader of this module, one writer's discipline: `aroute limits set` and
//! `clear` edit the section through [`render`], so its spelling and
//! indentation have exactly one source. The dashboard's `rpm` used to be read
//! here too and carried by `aroute sync`; that carry is gone (docs/35 Step 1),
//! because an unattended sync made a sixth writer of a block the operator
//! has to be the only one to write.

use ar_config::{Limit, Limits};

/// Renders the whole `limits:` block: only the rows that exist, only the arms
/// that are set, `refuse_unpriced` only when true — the same elisions serde's
/// `skip_serializing_if` makes, in the block style a reader can scan.
///
/// Callers do not render an empty block: [`Limits::is_empty`] means there is
/// no section to write, and every caller checks before it splices.
pub(crate) fn render(limits: &Limits) -> String {
    let mut out: Vec<String> = vec!["limits:".to_owned()];
    if !limits.default.is_empty() {
        out.push("  default:".to_owned());
        arms(&limits.default, 4, &mut out);
    }
    if !limits.keys.is_empty() {
        out.push("  keys:".to_owned());
        for (name, row) in &limits.keys {
            out.push(format!("    {name}:"));
            arms(row, 6, &mut out);
        }
    }
    out.join("\n") + "\n"
}

/// One row's set arms, indented `depth` spaces.
fn arms(row: &Limit, depth: usize, out: &mut Vec<String>) {
    let pad = " ".repeat(depth);
    if let Some(rpm) = row.rpm {
        out.push(format!("{pad}rpm: {rpm}"));
    }
    if let Some(usd) = row.usd_micros {
        out.push(format!("{pad}usd_micros: {usd}"));
    }
    if let Some(tokens) = row.tokens {
        out.push(format!("{pad}tokens: {tokens}"));
    }
    if row.refuse_unpriced {
        out.push(format!("{pad}refuse_unpriced: true"));
    }
    if let Some(model) = &row.model {
        // JSON string syntax is valid YAML double-quoted, and survives a combo
        // id with a colon or a leading symbol that a bare scalar would not.
        out.push(format!(
            "{pad}model: {}",
            serde_json::Value::from(model.as_str())
        ));
    }
    // The per-target ceilings, one `target: ceiling` line each. The target is
    // quoted for the same reason `model` is: a target is a path-like string
    // with slashes and colons in it, and a bare scalar would not survive.
    if !row.model_tokens.is_empty() {
        out.push(format!("{pad}model_tokens:"));
        for (target, ceiling) in &row.model_tokens {
            out.push(format!(
                "{pad}  {}: {ceiling}",
                serde_json::Value::from(target.as_str())
            ));
        }
    }
    if let Some(window) = &row.spend_window {
        out.push(format!("{pad}spend_window: {window}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_should_quote_the_model_scope_when_a_row_is_scoped() {
        let mut limits = Limits::default();
        limits.keys.insert(
            "k".to_owned(),
            Limit {
                tokens: Some(5),
                model: Some("test-model".to_owned()),
                ..Limit::default()
            },
        );
        assert!(render(&limits).ends_with("      tokens: 5\n      model: \"test-model\"\n"));
    }

    #[test]
    fn render_should_round_trip_a_scoped_row_through_the_config_parser() {
        let mut limits = Limits::default();
        limits.keys.insert(
            "k".to_owned(),
            Limit {
                tokens: Some(5),
                model: Some("a: b".to_owned()),
                ..Limit::default()
            },
        );
        let cfg = ar_config::Config::parse(&render(&limits), |_| Ok(None)).expect("parses");
        assert_eq!(cfg.limits, limits);
    }

    #[test]
    fn render_should_round_trip_the_per_target_ceilings() {
        let mut limits = Limits::default();
        let mut model_tokens = std::collections::BTreeMap::new();
        model_tokens.insert("nvidia/z-ai/glm-5.3".to_owned(), 500_000_000);
        model_tokens.insert(
            "kilocode/minimax/minimax-m3.1-flash:free".to_owned(),
            1_000_000_000,
        );
        limits.keys.insert(
            "k".to_owned(),
            Limit {
                tokens: Some(5),
                model_tokens,
                spend_window: Some("24h".to_owned()),
                ..Limit::default()
            },
        );
        let cfg = ar_config::Config::parse(&render(&limits), |_| Ok(None)).expect("parses");
        assert_eq!(cfg.limits, limits);
    }

    #[test]
    fn render_should_quote_a_target_that_looks_like_something_else() {
        let mut limits = Limits::default();
        let mut model_tokens = std::collections::BTreeMap::new();
        model_tokens.insert("a: b".to_owned(), 5);
        limits.keys.insert(
            "k".to_owned(),
            Limit {
                model_tokens,
                ..Limit::default()
            },
        );
        assert!(render(&limits).ends_with("      \"a: b\": 5\n"));
    }
}
