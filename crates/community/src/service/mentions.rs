//! @ 提及提取（写入时快照的解析半场）。
//!
//! token 规则与 users 用户名规则对齐（domain.rs validate_username）：
//! 3-32 字符、字母开头、仅字母/数字/下划线。@ 前是字母/数字/下划线视为
//! 邮箱形态（a@b.com），不解析；token 后跟 word 字符同样不完整，不解析。
//!
//! 渲染语义：内容保持纯文本 `@name`（客户端直接显示原文，不做 ID 替换）；
//! 本函数只产出"发帖瞬间 @ 了谁"，落 mention 表供通知与例外可见性使用。

const MENTION_MIN: usize = 3;
const MENTION_MAX: usize = 32;

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// 提取内容里的 @提及 token（保持原样大小写，解析由仓储按 key 小写匹配），去重保序。
pub(crate) fn extract_mention_names(content: &str) -> Vec<String> {
    let chars: Vec<char> = content.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '@' {
            i += 1;
            continue;
        }
        // 前一个字符是 word 字符 → 邮箱形态，跳过
        if i > 0 && is_word(chars[i - 1]) {
            i += 1;
            continue;
        }
        let start = i + 1;
        let mut end = start;
        while end < chars.len() && is_word(chars[end]) && end - start < MENTION_MAX {
            end += 1;
        }
        // token 后不能再跟 word 字符（否则是更长 token，不是合法提及）
        let followed_by_word = end < chars.len() && is_word(chars[end]);
        let token: String = chars[start..end].iter().collect();
        let valid_len = (MENTION_MIN..=MENTION_MAX).contains(&token.chars().count());
        let starts_ok = token.chars().next().is_some_and(|c| c.is_ascii_alphabetic());
        if !followed_by_word && valid_len && starts_ok {
            if !out.contains(&token) {
                out.push(token);
            }
            i = end;
        } else {
            i += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_simple_mentions() {
        let names = extract_mention_names("hi @alice and @bob_1!");
        assert_eq!(names, vec!["alice", "bob_1"]);
    }

    #[test]
    fn ignores_email_form() {
        let names = extract_mention_names("mail me at a@alice.com");
        assert!(names.is_empty(), "email-like @ must not resolve");
    }

    #[test]
    fn ignores_truncated_or_short_tokens() {
        assert!(extract_mention_names("@ab").is_empty(), "too short");
        // 超 32 字符的 token 被扫描截断 → 视为半个词，不解析
        let overlong = format!("@{}", "a".repeat(MENTION_MAX + 5));
        assert!(
            extract_mention_names(&overlong).is_empty(),
            "over-long token must not resolve"
        );
        let long = format!("@{}", "a".repeat(MENTION_MAX));
        assert_eq!(extract_mention_names(&long), vec!["a".repeat(MENTION_MAX)]);
    }

    #[test]
    fn ignores_token_followed_by_word_chars() {
        // "@aliceX" 是一个整体 token（非 alice），不产生 alice 提及
        let names = extract_mention_names("@aliceX");
        assert_eq!(names, vec!["aliceX"]);
    }

    #[test]
    fn dedupes_preserving_order() {
        let names = extract_mention_names("@alice then @bob then @alice again");
        assert_eq!(names, vec!["alice", "bob"]);
    }

    #[test]
    fn name_at_line_start_and_after_punctuation() {
        let names = extract_mention_names("@alice, 你好；@bob!");
        assert_eq!(names, vec!["alice", "bob"]);
    }
}
