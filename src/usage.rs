//! Review generation counters, never the audited session's token totals.
use super::*;

fn count(n: Option<u64>) -> String {
    let Some(n) = n else { return "未知".into() };
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',')
        }
        out.push(c)
    }
    out
}
pub fn label(review: &Value) -> String {
    let u = &review["usage"];
    let input = u["inputTokens"].as_u64();
    let output = u["outputTokens"].as_u64();
    let total = input.zip(output).and_then(|(i, o)| i.checked_add(o));
    let cache = u["cachedTokens"]
        .as_u64()
        .filter(|&c| c > 0 && input.is_some_and(|i| c <= i));
    let mut line = format!(
        "审核 Token {} · 输入 {} · 输出 {}",
        count(total),
        count(input),
        count(output)
    );
    if cache.is_some() {
        line += &format!(" · 其中缓存 {}", count(cache));
    }
    if let Some(n) = u["requests"].as_u64() {
        line += &format!(" · {n} 次请求");
    }
    line
}
pub fn action(v: &Value) -> String {
    if v["reused"] == true {
        "复用报告 · 本次审核 Token 0 · 未调用模型".into()
    } else {
        format!("本次{}", label(&v["review"]))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn review_not_session() {
        let v = json!({"usage":{"inputTokens":14817,"outputTokens":3037,"cachedTokens":1000,"requests":1}});
        assert_eq!(
            label(&v),
            "审核 Token 17,854 · 输入 14,817 · 输出 3,037 · 其中缓存 1,000 · 1 次请求"
        );
        assert!(label(&json!({"usage":{"inputTokens":320}})).contains("Token 未知"));
        assert!(action(&json!({"review":v,"reused":true})).contains("Token 0"));
    }
}
