use super::*;

pub struct Goose;

impl AgentAdapter for Goose {
    fn ids(&self) -> &'static [&'static str] {
        &["goose"]
    }

    fn args(&self, cx: &ArgsCx) -> Vec<String> {
        let mut args = vec!["run".into(), "-i".into(), "-".into(), "--no-session".into(), "--output-format".into(), "stream-json".into()];
        args.extend(cx.options.args.iter().cloned());
        if !cx.question {
            // Goose splits this one argument itself, not through a shell. Double quotes keep
            // spaces and apostrophes together; Windows backslashes are literal.
            let mut extension = format!("{MCP_NAME}:\"{}\"", cx.mcp.command);
            for arg in &cx.mcp.args {
                extension.push_str(&format!(" \"{arg}\""));
            }
            args.extend(["--with-extension".into(), extension]);
        }
        args
    }

    fn prompt_on_stdin(&self) -> bool {
        true
    }

    fn stdin_text(&self, preamble: &str, prompt: &str) -> String {
        format!("{preamble}{prompt}")
    }

    fn parse(&self, p: &mut StreamParser, v: &Value) -> Vec<AgentEvent> {
        match v["type"].as_str() {
            Some("message") if v["message"]["role"] == "assistant" => {
                let text = content_text(&v["message"]["content"]);
                if !text.is_empty() {
                    return vec![AgentEvent::TextDelta { text }];
                }
            }
            Some("complete") => {
                // These are turn totals, not deltas. A failed run can emit complete too.
                let input = v["input_tokens"].as_u64();
                let output = v["output_tokens"].as_u64();
                p.input_tokens = input.unwrap_or_default();
                p.output_tokens = output.unwrap_or_default();
                p.usage_reported = input.is_some() && output.is_some();
                p.cost_usd = v["cost_usd"].as_f64().filter(|cost| *cost >= 0.0);
            }
            Some("error") => {
                let message = v["error"].as_str().unwrap_or("Goose failed.").to_string();
                return vec![AgentEvent::Error { message, remediation: None, log: None }];
            }
            _ => {}
        }
        Vec::new()
    }

    fn required_flags(&self) -> (&'static [&'static str], &'static [&'static str]) {
        (&["run", "--help"], &["--instructions", "--no-session", "--output-format", "stream-json", "--with-extension"])
    }

    fn plain_fallback(&self) -> bool {
        false
    }

    fn missing_flags_error(&self) -> Option<(&'static str, &'static str)> {
        Some(("This Goose CLI doesn't support the required run options.", "Update Goose or select a compatible goose executable in Settings → AI."))
    }

    fn check_tool_server(&self, stop: &CancelToken) -> Result<(), ToolError> {
        cli_can_start(craft_anything_platform::self_cli_path().as_deref(), stop)
    }

    fn check_remote_tool_server(&self, host: &str, stop: &CancelToken) -> Result<(), ToolError> {
        remote_check(host, Some(stop))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn goose_reads_the_full_turn_from_stdin_even_on_retry() {
        let adapter = adapter_for("goose");
        let prompt = format!("Don't quote 'this'.\r\n{}\n終", "x".repeat(8261));
        let mcp = McpCommand::local_or_remote(true, None, None);
        let args = build_args(adapter.as_ref(), &BackendOptions::default(), &prompt, "P:\n", &mcp, Some("old"), Access::Build);
        assert_eq!(
            args,
            ["run", "-i", "-", "--no-session", "--output-format", "stream-json", "--with-extension", r#"craft-anything:"craft-anything-cli" "mcp""#]
        );
        assert!(adapter.prompt_on_stdin() && !adapter.resumes() && adapter.streams_json());
        assert_eq!(adapter.stdin_text("P:\n", &prompt), format!("P:\n{prompt}"));
    }

    #[test]
    fn goose_keeps_windows_paths_in_one_extension_argument() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("My Tools").join("goose.exe");
        std::fs::create_dir(dir.path().join("My Tools")).unwrap();
        std::fs::write(&exe, []).unwrap();
        let options = BackendOptions { command: Some(exe.display().to_string()), ..Default::default() };
        let config =
            BackendConfig { name: "Goose".into(), kind: crate::BackendKind::AgentCli, model: "goose".into(), base_url: None, ssh_host: None, enabled: true };
        assert_eq!(program_of(&config, &options).unwrap(), exe.display().to_string());
        let mcp = McpCommand {
            command: r"Program Files\Craft Anything\craft-anything-cli.exe".into(),
            args: ["mcp", "--project", r"Example's work\test", "--inbox", r"Build notes"].map(String::from).to_vec(),
            notes: None,
        };
        let adapter = AgentAdapters::built_in().for_backend("goose", &options);
        let args = build_args(adapter.as_ref(), &options, "hello", "", &mcp, None, Access::CleanRoomBuild);
        let expected =
            r#"craft-anything:"Program Files\Craft Anything\craft-anything-cli.exe" "mcp" "--project" "Example's work\test" "--inbox" "Build notes""#;
        assert!(args.windows(2).any(|pair| pair == ["--with-extension", expected]), "{args:?}");
    }

    #[test]
    fn incompatible_goose_help_never_falls_back_to_a_positional_prompt() {
        let adapter = adapter_for("goose");
        let (help, needed) = adapter.required_flags();
        // The test executable accepts --help but has none of Goose's run options.
        let exe = std::env::current_exe().unwrap();
        assert_eq!(help, ["run", "--help"]);
        assert_eq!(verify_flags(Process::new(exe), help, needed), Some(false));
        assert!(!adapter.plain_fallback() && adapter.missing_flags_error().is_some());
    }

    #[test]
    fn goose_stream_separates_answers_errors_and_usage() {
        let mut p = StreamParser::new(adapter_for("goose"));
        assert!(p.line(r#"{"type":"message","message":{"role":"user","content":[{"type":"text","text":"prompt"}]}}"#).is_empty());
        let answer = p.line(r#"{"type":"message","message":{"role":"assistant","content":[{"type":"text","text":"reply"}]}}"#);
        assert!(matches!(answer.as_slice(), [AgentEvent::TextDelta { text }] if text == "reply"));
        p.line(r#"{"type":"complete","input_tokens":512,"output_tokens":42,"cost_usd":0.01}"#);
        assert_eq!((p.input_tokens, p.output_tokens, p.cost_usd), (512, 42, Some(0.01)));
        assert!(p.usage_reported);
        assert!(matches!(p.line(r#"{"type":"error","error":"failed"}"#).as_slice(), [AgentEvent::Error { message, .. }] if message == "failed"));
    }
}
