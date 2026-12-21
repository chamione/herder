//! What a tool call does, in a line a chat shows as one step of a running turn.

use serde_json::Value;

/// The most characters of a step's title; a longer one ends in "…".
pub const TITLE_CHARS: usize = 120;

/// The title of the call of the tool `name` with `input`, such as "Read `main.rs`".
pub fn title(name: &str, input: &Value) -> String {
    let arg = |key: &str| input.get(key).and_then(Value::as_str);
    let path = || {
        ["file_path", "path", "notebook_path"]
            .into_iter()
            .find_map(arg)
            .map(short_path)
    };
    let title = match name {
        "Bash" | "shell" | "exec_command" | "local_shell" => match command(input) {
            Some(command) => format!("Ran `{}`", first_line(&command)),
            None => "Ran a command".to_owned(),
        },
        "Read" | "NotebookRead" => with("Read", path()),
        "Write" => with("Wrote", path()),
        "Edit" | "MultiEdit" | "NotebookEdit" => with("Edited", path()),
        "apply_patch" => "Edited files".to_owned(),
        "Grep" | "Glob" => match arg("pattern") {
            Some(pattern) => format!("Searched for `{}`", first_line(pattern)),
            None => "Searched files".to_owned(),
        },
        "LS" => with("Listed", path()),
        "WebFetch" => match arg("url") {
            Some(url) => format!("Fetched {url}"),
            None => "Fetched a page".to_owned(),
        },
        "WebSearch" | "web_search" => match arg("query") {
            Some(query) => format!("Searched the web for “{}”", first_line(query)),
            None => "Searched the web".to_owned(),
        },
        "TodoWrite" | "update_plan" => "Updated the plan".to_owned(),
        "Task" | "Agent" => match arg("description") {
            Some(description) => format!("Delegated: {}", first_line(description)),
            None => "Delegated a task".to_owned(),
        },
        name => match name.strip_prefix("mcp__") {
            Some(rest) => match rest.split_once("__") {
                Some((server, tool)) => format!("Used {server}: {tool}"),
                None => format!("Used {rest}"),
            },
            None => format!("Used {name}"),
        },
    };
    clip(&title)
}

/// `verb`, with what it works on when known: "Read `main.rs`".
fn with(verb: &str, what: Option<String>) -> String {
    match what {
        Some(what) => format!("{verb} `{what}`"),
        None => verb.to_owned(),
    }
}

/// The command a shell call runs: a string, or an argument list, whose script it is when it
/// runs one with `sh -c`.
fn command(input: &Value) -> Option<String> {
    ["command", "cmd"]
        .into_iter()
        .find_map(|key| match input.get(key)? {
            Value::String(command) => Some(command.clone()),
            Value::Array(parts) => {
                let parts: Vec<&str> = parts.iter().filter_map(Value::as_str).collect();
                match parts.as_slice() {
                    [shell, "-lc" | "-c", script] if shell.ends_with("sh") => {
                        Some((*script).to_owned())
                    }
                    _ => Some(parts.join(" ")),
                }
            }
            _ => None,
        })
        .filter(|command| !command.trim().is_empty())
}

/// The last two parts of `path`, enough to tell a file in a chat: `src/main.rs`.
fn short_path(path: &str) -> String {
    let parts: Vec<&str> = path.trim_end_matches('/').rsplit('/').take(2).collect();
    parts.into_iter().rev().collect::<Vec<_>>().join("/")
}

fn first_line(text: &str) -> &str {
    text.trim().lines().next().unwrap_or_default().trim()
}

/// `text`, at most [`TITLE_CHARS`] characters, ending in "…" when cut, with a code span it
/// cuts closed.
fn clip(text: &str) -> String {
    if text.chars().count() <= TITLE_CHARS {
        return text.to_owned();
    }
    let mut clipped: String = text.chars().take(TITLE_CHARS - 1).collect();
    if clipped.matches('`').count() % 2 == 1 {
        clipped.pop();
        clipped.push_str("…`");
    } else {
        clipped.push('…');
    }
    clipped
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_call_reads_as_what_it_does() {
        let cases = [
            (
                "Bash",
                json!({"command": "cargo test\nmore"}),
                "Ran `cargo test`",
            ),
            (
                "exec_command",
                json!({"cmd": ["bash", "-lc", "ls -la"]}),
                "Ran `ls -la`",
            ),
            (
                "Read",
                json!({"file_path": "/work/herder/src/main.rs"}),
                "Read `src/main.rs`",
            ),
            ("Edit", json!({"file_path": "lib.rs"}), "Edited `lib.rs`"),
            (
                "Grep",
                json!({"pattern": "fn main"}),
                "Searched for `fn main`",
            ),
            (
                "WebSearch",
                json!({"query": "slack agents"}),
                "Searched the web for “slack agents”",
            ),
            (
                "mcp__herder__spawn",
                json!({"prompt": "x"}),
                "Used herder: spawn",
            ),
            ("Mystery", json!({}), "Used Mystery"),
            ("Bash", json!({}), "Ran a command"),
        ];
        for (name, input, title) in cases {
            assert_eq!(super::title(name, &input), title, "{name} {input}");
        }
    }

    #[test]
    fn a_long_title_is_cut_with_its_code_span_closed() {
        let long = "x".repeat(300);
        let title = title("Bash", &json!({ "command": long }));
        assert_eq!(title.chars().count(), TITLE_CHARS);
        assert!(title.ends_with("…`"), "{title}");
    }
}
