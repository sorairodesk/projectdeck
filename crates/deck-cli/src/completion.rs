//! シェルの補完（`completion bash|zsh`、#267）。コマンド・指定・決まった値を補い、`--id` は
//! サービスに聞いて今ある ID を補う（隠しコマンド `__ids`。届かなければ何も出さない）。
//!
//! 使い方: `source <(deck-cli completion bash)`（zsh は `source <(deck-cli completion zsh)`）。

pub const COMPLETION_USAGE: &str = "deck-cli completion bash|zsh
    補完のスクリプトを出す。~/.bashrc か ~/.zshrc に source <(deck-cli completion bash) のように書く。";

/// サブコマンドと、受ける指定。
struct Action {
    name: &'static str,
    options: &'static [&'static str],
}

struct Command {
    name: &'static str,
    actions: &'static [Action],
    /// サブコマンドのないコマンド（`search`）の指定。
    options: &'static [&'static str],
}

const COMMANDS: &[Command] = &[
    Command {
        name: "report",
        actions: &[Action {
            name: "post",
            options: &[
                "--project",
                "--title",
                "--summary",
                "--author",
                "--issue",
                "--pr",
                "--server",
                "--key",
            ],
        }],
        options: &[],
    },
    Command {
        name: "thread",
        actions: &[
            Action {
                name: "new",
                options: &[
                    "--project",
                    "--title",
                    "--body",
                    "--author",
                    "--server",
                    "--key",
                ],
            },
            Action {
                name: "post",
                options: &["--thread", "--body", "--author", "--server", "--key"],
            },
            Action {
                name: "draft",
                options: &["--post", "--text", "--file", "--server"],
            },
        ],
        options: &[],
    },
    Command {
        name: "board",
        actions: &[
            Action {
                name: "drift",
                options: &["--project", "--server"],
            },
            Action {
                name: "take",
                options: &["--track", "--column", "--server", "--key"],
            },
        ],
        options: &[],
    },
    Command {
        name: "attention",
        actions: &[
            Action {
                name: "list",
                options: &["--project", "--json", "--server"],
            },
            Action {
                name: "stats",
                options: &["--utc-offset", "--json", "--server"],
            },
            Action {
                name: "calibration",
                options: &["--weeks", "--project", "--json", "--server"],
            },
            Action {
                name: "limits",
                options: &[
                    "--project",
                    "--limit",
                    "--daily",
                    "--clear",
                    "--key",
                    "--json",
                    "--server",
                ],
            },
            Action {
                name: "answer",
                options: &[
                    "--id",
                    "--choice",
                    "--edits",
                    "--text",
                    "--allow",
                    "--deny",
                    "--dismiss",
                    "--key",
                    "--json",
                    "--server",
                ],
            },
        ],
        options: &[],
    },
    Command {
        name: "track",
        actions: &[
            Action {
                name: "list",
                options: &["--project", "--column", "--json", "--server"],
            },
            Action {
                name: "show",
                options: &["--id", "--json", "--server"],
            },
            Action {
                name: "provenance",
                options: &["--id", "--repo", "--pr", "--json", "--server"],
            },
            Action {
                name: "places",
                options: &["--project", "--id", "--json", "--server"],
            },
            Action {
                name: "model-suggestion",
                options: &["--kind", "--project", "--json", "--server"],
            },
        ],
        options: &[],
    },
    Command {
        name: "idea",
        actions: &[
            Action {
                name: "add",
                options: &[
                    "--text",
                    "--file",
                    "--project",
                    "--repo",
                    "--key",
                    "--json",
                    "--server",
                ],
            },
            Action {
                name: "list",
                options: &["--state", "--project", "--json", "--server"],
            },
            Action {
                name: "show",
                options: &["--id", "--json", "--server"],
            },
        ],
        options: &[],
    },
    Command {
        name: "gateway-reads",
        actions: &[
            Action {
                name: "list",
                options: &["--json", "--server"],
            },
            Action {
                name: "allow",
                options: &["--json", "--server"],
            },
            Action {
                name: "deny",
                options: &["--json", "--server"],
            },
        ],
        options: &[],
    },
    Command {
        name: "review-scores",
        actions: &[],
        options: &["--project", "--days", "--server"],
    },
    Command {
        name: "search",
        actions: &[],
        options: &["--project", "--json", "--server"],
    },
    Command {
        name: "search-stats",
        actions: &[],
        options: &["--surface", "--days", "--server"],
    },
    Command {
        name: "perf",
        actions: &[],
        options: &["--days", "--json", "--server"],
    },
    Command {
        name: "weekly",
        actions: &[],
        options: &["--days", "--project", "--json", "--server"],
    },
    Command {
        name: "cost",
        actions: &[],
        options: &["--days", "--project", "--json", "--server"],
    },
    Command {
        name: "run-tally",
        actions: &[],
        options: &["--days", "--project", "--json", "--server"],
    },
    Command {
        name: "time-use",
        actions: &[],
        options: &["--days", "--project", "--json", "--server"],
    },
    Command {
        name: "harness",
        actions: &[],
        options: &["--project", "--json", "--server"],
    },
    Command {
        name: "queue",
        actions: &[
            Action {
                name: "list",
                options: &["--project", "--all", "--json", "--server"],
            },
            Action {
                name: "move",
                options: &["--id", "--pr", "--to", "--key", "--json", "--server"],
            },
            Action {
                name: "remove",
                options: &["--id", "--pr", "--yes", "--key", "--json", "--server"],
            },
        ],
        options: &[],
    },
    Command {
        name: "mcp-calls",
        actions: &[],
        options: &[
            "--days",
            "--tool",
            "--project",
            "--via",
            "--caller",
            "--failed",
            "--limit",
            "--json",
            "--server",
        ],
    },
    Command {
        name: "overnight",
        actions: &[
            Action {
                name: "status",
                options: &["--json", "--server"],
            },
            Action {
                name: "on",
                options: &["--until", "--utc-offset", "--json", "--server"],
            },
            Action {
                name: "off",
                options: &["--json", "--server"],
            },
            Action {
                name: "summary",
                options: &["--json", "--server"],
            },
        ],
        options: &[],
    },
    Command {
        name: "bot",
        actions: &[
            Action {
                name: "status",
                options: &["--json", "--server"],
            },
            Action {
                name: "pause",
                options: &["--note", "--yes", "--json", "--server"],
            },
            Action {
                name: "resume",
                options: &["--yes", "--json", "--server"],
            },
            Action {
                name: "cancel",
                options: &["--yes", "--json", "--server"],
            },
            Action {
                name: "release",
                options: &["--evidence", "--json", "--server"],
            },
        ],
        options: &[],
    },
    Command {
        name: "hosts",
        actions: &[
            Action {
                name: "list",
                options: &["--json", "--server"],
            },
            Action {
                name: "status",
                options: &["--jobs", "--json", "--server"],
            },
        ],
        options: &[],
    },
    Command {
        name: "notify",
        actions: &[
            Action {
                name: "show",
                options: &["--json", "--server"],
            },
            Action {
                name: "on",
                options: &["--json", "--server"],
            },
            Action {
                name: "off",
                options: &["--json", "--server"],
            },
            Action {
                name: "set",
                options: &[
                    "--ntfy-server",
                    "--topic",
                    "--detail",
                    "--click",
                    "--delay",
                    "--renotify-after",
                    "--renotify-max",
                    "--json",
                    "--server",
                ],
            },
            Action {
                name: "reset",
                options: &["--yes", "--json", "--server"],
            },
            Action {
                name: "test",
                options: &["--json", "--server"],
            },
            Action {
                name: "log",
                options: &["--attention", "--limit", "--json", "--server"],
            },
        ],
        options: &[],
    },
    Command {
        name: "mcp-servers",
        actions: &[
            Action {
                name: "list",
                options: &["--json", "--server"],
            },
            Action {
                name: "test",
                options: &["--name", "--json", "--server"],
            },
            Action {
                name: "remove",
                options: &["--name", "--yes", "--json", "--server"],
            },
            Action {
                name: "import",
                options: &[
                    "--from",
                    "--file",
                    "--preview",
                    "--pick",
                    "--all",
                    "--yes",
                    "--json",
                    "--server",
                ],
            },
        ],
        options: &[],
    },
    Command {
        name: "measurement",
        actions: &[
            Action {
                name: "list",
                options: &["--json", "--server"],
            },
            Action {
                name: "set",
                options: &[
                    "--track",
                    "--idea",
                    "--metric",
                    "--direction",
                    "--baseline",
                    "--target",
                    "--noise",
                    "--seeds",
                    "--held-out",
                    "--forbidden",
                    "--rule",
                    "--json",
                    "--server",
                ],
            },
            Action {
                name: "remove",
                options: &["--track", "--idea", "--server"],
            },
            Action {
                name: "record",
                options: &[
                    "--track",
                    "--idea",
                    "--candidate",
                    "--value",
                    "--by",
                    "--measured-at",
                    "--key",
                    "--json",
                    "--server",
                ],
            },
            Action {
                name: "results",
                options: &["--track", "--idea", "--json", "--server"],
            },
        ],
        options: &[],
    },
    Command {
        name: "export",
        actions: &[],
        options: &[
            "--project",
            "--out",
            "--json",
            "--decision-packs",
            "--server",
        ],
    },
    Command {
        name: "completion",
        actions: &[
            Action {
                name: "bash",
                options: &[],
            },
            Action {
                name: "zsh",
                options: &[],
            },
        ],
        options: &[],
    },
];

/// 決まった値を取る指定と、その値。
const VALUES: &[(&str, &str)] = &[
    ("--column", "idea todo in_progress preview done all"),
    ("--surface", "find vault palette terminal"),
    ("--allow", "once always"),
    ("--choice", "recommended"),
    ("--state", "saved creating column_pending promoted"),
    ("--utc-offset", "+09:00 +00:00"),
    ("--direction", "higher lower"),
    ("--rule", "beats_baseline reaches_target both"),
    ("--via", "dot duet cloud_track cloud_board cloud_agent"),
    ("--until", "06:00 07:00 08:00 09:00"),
    ("--detail", "on off"),
    ("--from", "claude-code"),
    ("--renotify-after", "60 120 240 480"),
    ("--renotify-max", "0 1 2 3 4 5"),
    ("--kind", "implement research review optimize docs"),
];

/// bash の補完のスクリプト。
pub fn bash_script() -> String {
    let names: Vec<&str> = COMMANDS.iter().map(|c| c.name).collect();
    let mut s = String::from(
        "# deck-cli の補完（deck-cli completion bash が出したもの）\n_deck_cli() {\n    local cur prev cmd act opts\n    cur=\"${COMP_WORDS[COMP_CWORD]}\"\n    prev=\"${COMP_WORDS[COMP_CWORD-1]}\"\n    cmd=\"${COMP_WORDS[1]}\"\n    act=\"${COMP_WORDS[2]}\"\n",
    );
    s.push_str(&format!(
        "    if [[ $COMP_CWORD -eq 1 ]]; then\n        COMPREPLY=($(compgen -W \"{} --help\" -- \"$cur\"))\n        return\n    fi\n",
        names.join(" ")
    ));
    s.push_str("    case \"$prev\" in\n");
    for (option, values) in VALUES {
        s.push_str(&format!(
            "        {option}) COMPREPLY=($(compgen -W \"{values}\" -- \"$cur\")); return ;;\n"
        ));
    }
    s.push_str("        --file) COMPREPLY=($(compgen -f -- \"$cur\")); return ;;\n");
    s.push_str("        --track) COMPREPLY=($(compgen -W \"$(deck-cli __ids track 2>/dev/null)\" -- \"$cur\")); return ;;\n");
    s.push_str("        --idea) COMPREPLY=($(compgen -W \"$(deck-cli __ids idea 2>/dev/null)\" -- \"$cur\")); return ;;\n");
    s.push_str("        --attention) COMPREPLY=($(compgen -W \"$(deck-cli __ids attention 2>/dev/null)\" -- \"$cur\")); return ;;\n");
    s.push_str("        --name) [[ $cmd == mcp-servers ]] && COMPREPLY=($(compgen -W \"$(deck-cli __ids mcp-servers 2>/dev/null)\" -- \"$cur\")); return ;;\n");
    s.push_str(
        "        --id)\n            case \"$cmd\" in\n                attention|track|idea|queue) COMPREPLY=($(compgen -W \"$(deck-cli __ids \"$cmd\" 2>/dev/null)\" -- \"$cur\")) ;;\n            esac\n            return ;;\n",
    );
    s.push_str("    esac\n");
    s.push_str("    if [[ $COMP_CWORD -eq 2 ]]; then\n        case \"$cmd\" in\n");
    for command in COMMANDS.iter().filter(|c| !c.actions.is_empty()) {
        let actions: Vec<&str> = command.actions.iter().map(|a| a.name).collect();
        s.push_str(&format!(
            "            {}) COMPREPLY=($(compgen -W \"{}\" -- \"$cur\")); return ;;\n",
            command.name,
            actions.join(" ")
        ));
    }
    s.push_str("        esac\n    fi\n    case \"$cmd $act\" in\n");
    for command in COMMANDS {
        for action in command.actions.iter().filter(|a| !a.options.is_empty()) {
            s.push_str(&format!(
                "        \"{} {}\") opts=\"{}\" ;;\n",
                command.name,
                action.name,
                action.options.join(" ")
            ));
        }
        if !command.options.is_empty() {
            s.push_str(&format!(
                "        \"{} \"*) opts=\"{}\" ;;\n",
                command.name,
                command.options.join(" ")
            ));
        }
    }
    s.push_str("        *) opts=\"\" ;;\n    esac\n");
    s.push_str(
        "    if [[ $cur == -* ]]; then\n        COMPREPLY=($(compgen -W \"$opts\" -- \"$cur\"))\n    else\n        COMPREPLY=($(compgen -f -- \"$cur\"))\n    fi\n}\ncomplete -F _deck_cli deck-cli\n",
    );
    s
}

/// zsh の補完のスクリプト。zsh の bash 互換の補完で、bash と同じものを使う。
pub fn zsh_script() -> String {
    format!(
        "# deck-cli の補完（deck-cli completion zsh が出したもの）\nautoload -U +X compinit && compinit\nautoload -U +X bashcompinit && bashcompinit\n{}",
        bash_script()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_command_and_option_is_in_the_script() {
        let script = bash_script();
        for command in COMMANDS {
            assert!(script.contains(command.name));
            for action in command.actions {
                for option in action.options {
                    assert!(script.contains(option), "{option} がない");
                }
            }
        }
        assert!(script.contains("deck-cli __ids \"$cmd\""));
        assert!(script.contains("deck-cli __ids mcp-servers"));
        assert!(script.contains("deck-cli __ids attention"));
        assert!(script.ends_with("complete -F _deck_cli deck-cli\n"));
        assert!(zsh_script().contains("bashcompinit"));
    }

    /// bash があれば、スクリプトが bash の文として読めるかを確かめる。
    #[test]
    fn bash_can_read_the_script() {
        let Ok(mut child) = std::process::Command::new("bash")
            .arg("-n")
            .stdin(std::process::Stdio::piped())
            .spawn()
        else {
            return;
        };
        use std::io::Write;
        child
            .stdin
            .take()
            .unwrap()
            .write_all(bash_script().as_bytes())
            .unwrap();
        assert!(child.wait().unwrap().success());
    }
}
