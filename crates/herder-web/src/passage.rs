//! Commenting on a selected passage of an assistant message, as the Mac app's
//! `PassageCommentField` and the Linux app's (`linux/src/passage_comment.rs`): the passage
//! becomes ordinary quoted prompt text, the comment after it, put at the top of the composer.
//! `passage_view` finds the selection and asks for the comment.

/// The prompt text quoting `quote`, code kept in a fence it cannot close, with `comment` after
/// it; `None` for a blank quote. A line of either that starts with `>` is escaped, so the
/// comment never joins the quote.
pub fn prompt(quote: &str, comment: &str, code: bool) -> Option<String> {
    let raw = quote.replace("\r\n", "\n").replace('\r', "\n");
    if raw.trim().is_empty() {
        return None;
    }
    let mut lines: Vec<String> = raw
        .lines()
        .map(|line| line.trim_end_matches([' ', '\t']).to_owned())
        .collect();
    while lines.first().is_some_and(String::is_empty) {
        lines.remove(0);
    }
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    if code {
        let mut run = 0;
        let mut longest = 0;
        for ch in raw.chars() {
            run = if ch == '`' { run + 1 } else { 0 };
            longest = longest.max(run);
        }
        let fence = "`".repeat(3.max(longest + 1));
        lines.insert(0, fence.clone());
        lines.push(fence);
    } else {
        for line in &mut lines {
            if line.trim_start_matches([' ', '\t']).starts_with('>') {
                line.insert(
                    line.len() - line.trim_start_matches([' ', '\t']).len(),
                    '\\',
                );
            }
        }
    }
    let mut text = lines
        .iter()
        .map(|line| {
            if line.is_empty() {
                ">".to_owned()
            } else {
                format!("> {line}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    if !comment.trim().is_empty() {
        text.push_str("\n\n");
        text.push_str(
            &comment
                .trim()
                .split('\n')
                .map(|line| {
                    let trimmed = line.trim_start_matches([' ', '\t']);
                    if trimmed.starts_with('>') {
                        format!("{}\\{trimmed}", &line[..line.len() - trimmed.len()])
                    } else {
                        line.to_owned()
                    }
                })
                .collect::<Vec<_>>()
                .join("\n"),
        );
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_comment_markers_and_preserves_nonbreaking_space() {
        assert_eq!(
            prompt("one\u{00a0} \t\ntwo\t", "> Why?\n  > Again", false).as_deref(),
            Some("> one\u{00a0}\n> two\n\n\\> Why?\n  \\> Again")
        );
    }
    #[test]
    fn quotes_do_not_swallow_comments() {
        assert_eq!(
            prompt("first  \n\n> second\t", "Explain", false).as_deref(),
            Some("> first\n>\n> \\> second\n\nExplain")
        );
        assert_eq!(prompt(" \n\t", "Explain", false), None);
    }
    #[test]
    fn code_keeps_indentation_and_cannot_close_its_fence() {
        assert_eq!(
            prompt("  x\n```\n> y", "Why?", true).as_deref(),
            Some("> ````\n>   x\n> ```\n> > y\n> ````\n\nWhy?")
        );
    }
}
