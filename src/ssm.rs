use std::{
    collections::BTreeMap,
    process::Stdio,
    sync::{Arc, Mutex},
};

use anyhow::Result;
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::{Child, Command},
    task::JoinHandle,
};

use crate::{aws_settings, config::ConnectionConfig};

const OUTPUT_LIMIT: usize = 8 * 1024;

// Keep discovery and the tunnel in the same process group so Cancel stops either phase.
const ASG_SESSION_SCRIPT: &str = r#"
filters=$1
profile=$2
region=$3
shift 3

run_aws() {
    runner=$1
    shift
    if [ -n "$region" ]; then set -- --region "$region" "$@"; fi
    if [ -n "$profile" ]; then set -- --profile "$profile" "$@"; fi
    "$runner" aws "$@"
}

result=$(run_aws command ssm describe-instance-information --filters "$filters" \
    --query "sort(InstanceInformationList[?PingStatus=='Online' && ResourceType=='EC2Instance'].InstanceId)[0]" \
    --output json) || exit $?
case "$result" in
    null)
        printf '%s\n' 'TargetNotConnected: No SSM Online EC2 instance found in this Auto Scaling group.' >&2
        exit 1 ;;
    \"i-*\")
        target=${result#\"}
        target=${target%\"} ;;
    *)
        printf '%s\n' 'AWS CLI returned an unexpected Auto Scaling group lookup result.' >&2
        exit 1 ;;
esac
printf 'Selected SSM target %s\n' "$target" >&2
run_aws exec ssm start-session --target "$target" "$@"
"#;

#[derive(Default)]
struct SessionOutput {
    diagnostics: String,
    dirty: bool,
    flags: SessionFlags,
    session_id: Option<String>,
}

#[derive(Clone, Copy, Default)]
pub struct SessionFlags {
    pub ready: bool,
    pub destination_failed: bool,
}

pub struct SessionProcess {
    pub child: Child,
    output: Arc<Mutex<SessionOutput>>,
    readers: Vec<JoinHandle<()>>,
}

impl SessionProcess {
    pub fn capture(mut child: Child, expected_port: Option<u16>) -> Self {
        let output = Arc::new(Mutex::new(SessionOutput::default()));
        let mut readers = Vec::new();
        if let Some(stdout) = child.stdout.take() {
            readers.push(tokio::spawn(capture_output(
                stdout,
                output.clone(),
                expected_port,
                true,
            )));
        }
        if let Some(stderr) = child.stderr.take() {
            readers.push(tokio::spawn(capture_output(
                stderr,
                output.clone(),
                expected_port,
                false,
            )));
        }
        Self {
            child,
            output,
            readers,
        }
    }

    pub fn sync_output(&self, diagnostics: &mut String) -> SessionFlags {
        let mut output = self
            .output
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if output.dirty {
            diagnostics.clone_from(&output.diagnostics);
            output.dirty = false;
        }
        output.flags
    }

    pub fn output_finished(&self) -> bool {
        self.readers.iter().all(JoinHandle::is_finished)
    }
}

impl Drop for SessionProcess {
    fn drop(&mut self) {
        for reader in &self.readers {
            reader.abort();
        }
    }
}

pub fn spawn_session(config: &ConnectionConfig) -> Result<SessionProcess> {
    if is_interactive(config) {
        anyhow::bail!("interactive shells require a terminal; choose a port-forwarding document");
    }
    let expected_port = config
        .parameters
        .get("localPortNumber")
        .map(|port| port.parse::<u16>())
        .transpose()
        .map_err(|_| anyhow::anyhow!("localPortNumber must be a port from 1 to 65535"))?;
    if expected_port == Some(0) {
        anyhow::bail!("localPortNumber must be a port from 1 to 65535");
    }
    let mut command = command_for(config)?;
    let child = command
        .process_group(0)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    Ok(SessionProcess::capture(child, expected_port))
}

async fn capture_output(
    mut reader: impl AsyncRead + Unpin,
    output: Arc<Mutex<SessionOutput>>,
    expected_port: Option<u16>,
    stdout: bool,
) {
    let mut bytes = [0; 1024];
    let mut line = Vec::new();
    let mut oversized = false;
    let mut private_key = false;
    loop {
        match reader.read(&mut bytes).await {
            Ok(0) | Err(_) => break,
            Ok(count) => {
                for byte in &bytes[..count] {
                    if *byte == b'\n' || *byte == b'\r' {
                        record_line(
                            &output,
                            &line,
                            oversized,
                            expected_port,
                            stdout,
                            &mut private_key,
                        );
                        line.clear();
                        oversized = false;
                    } else if line.len() < OUTPUT_LIMIT {
                        line.push(*byte);
                    } else {
                        oversized = true;
                    }
                }
            }
        }
    }
    record_line(
        &output,
        &line,
        oversized,
        expected_port,
        stdout,
        &mut private_key,
    );
}

fn record_line(
    output: &Mutex<SessionOutput>,
    bytes: &[u8],
    oversized: bool,
    expected_port: Option<u16>,
    stdout: bool,
    private_key: &mut bool,
) {
    if bytes.is_empty() && !oversized {
        return;
    }
    let line = String::from_utf8_lossy(bytes);
    let line = line.trim();
    let mut output = output.lock().unwrap_or_else(|error| error.into_inner());
    if stdout && !oversized && !*private_key {
        if let Some(id) = line.strip_prefix("Starting session with SessionId: ") {
            output.session_id = Some(id.trim().to_owned());
        }
        // shortcut: AWS plugin has no readiness API; fail closed if its port-open message changes.
        if let Some((port, id)) = line
            .strip_prefix("Port ")
            .and_then(|line| line.split_once(" opened for sessionId "))
        {
            if let Ok(port) = port.parse::<u16>() {
                output.flags.ready |= port != 0
                    && expected_port.is_none_or(|expected| expected == port)
                    && output.session_id.as_deref() == Some(id.trim_end_matches('.'));
            }
        }
    }
    let begins_key = line.contains("-----BEGIN") && line.contains("PRIVATE KEY");
    let ends_key = line.contains("-----END") && line.contains("PRIVATE KEY");
    let sanitized = if oversized || begins_key || *private_key {
        "[Sensitive or oversized diagnostic line omitted]".to_owned()
    } else {
        sanitize_diagnostic(line)
    };
    *private_key = (begins_key || *private_key) && !ends_key;
    output.flags.destination_failed |= sanitized
        .to_ascii_lowercase()
        .contains("connection to destination port failed");
    output.dirty = true;
    output.diagnostics.push_str(&sanitized);
    output.diagnostics.push('\n');
    if output.diagnostics.len() > OUTPUT_LIMIT {
        let mut cut = output.diagnostics.len() - OUTPUT_LIMIT;
        while !output.diagnostics.is_char_boundary(cut) {
            cut += 1;
        }
        output.diagnostics.drain(..cut);
    }
}

pub fn sanitize_diagnostic(line: &str) -> String {
    let lower = line.to_ascii_lowercase();
    if [
        "authorization",
        "x-amz-security-token",
        "x-amz-credential",
        "x-amz-signature",
        "aws_access_key_id",
        "aws_secret_access_key",
        "aws_session_token",
        "accesskeyid",
        "secretaccesskey",
        "sessiontoken",
        "tokenvalue",
        "access_token",
        "refresh_token",
        "clientsecret",
        "client_secret",
        "password",
        "bearer ",
        "token=",
        "token:",
        "token\":",
        "token':",
        "private key",
    ]
    .iter()
    .any(|key| lower.contains(key))
        || line
            .split(|ch: char| !ch.is_ascii_alphanumeric())
            .any(|word| word.len() >= 16 && (word.starts_with("AKIA") || word.starts_with("ASIA")))
    {
        return "[Sensitive diagnostic line omitted]".to_owned();
    }
    line.split_whitespace()
        .map(|word| {
            if (word.contains("://") && (word.contains('?') || word.contains('@')))
                || (word.len() >= 40
                    && word
                        .chars()
                        .all(|ch| ch.is_ascii_alphanumeric() || "+/=_-".contains(ch)))
            {
                "[Sensitive value omitted]"
            } else {
                word
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn is_interactive(config: &ConnectionConfig) -> bool {
    matches!(
        config.document_name.as_deref(),
        None | Some(
            "AWS-StartInteractiveCommand" | "SSM-SessionManagerRunShell" | "AWS-StartSSHSession"
        )
    )
}

fn command_for(config: &ConnectionConfig) -> Result<Command> {
    let mut command = if let Some(group) = config.target.strip_prefix("asg:") {
        if group.trim().is_empty() {
            anyhow::bail!("asg: requires an Auto Scaling group name");
        }
        if config.extra_args.iter().any(|arg| {
            matches!(
                arg.split_once('=').map_or(arg.as_str(), |(flag, _)| flag),
                "--profile" | "--region" | "--endpoint-url" | "--target" | "--no-sign-request"
            )
        }) {
            anyhow::bail!("extra_args cannot override AWS lookup settings for an asg: target");
        }
        let filters = serde_json::json!([{
            "Key": "tag:aws:autoscaling:groupName",
            "Values": [group]
        }]);
        let mut command = aws_settings::command("/bin/sh");
        command.args(["-c", ASG_SESSION_SCRIPT, "ssmux-asg"]);
        command.arg(filters.to_string());
        command.arg(config.profile.as_deref().unwrap_or_default());
        command.arg(config.region.as_deref().unwrap_or_default());
        command
    } else {
        let mut command = aws_settings::command("aws");
        if let Some(profile) = &config.profile {
            command.arg("--profile").arg(profile);
        }
        if let Some(region) = &config.region {
            command.arg("--region").arg(region);
        }
        command.args(["ssm", "start-session", "--target", &config.target]);
        command
    };
    if let Some(document_name) = &config.document_name {
        command.arg("--document-name").arg(document_name);
    }
    if let Some(parameters) = parameters_argument(&config.parameters) {
        command.arg("--parameters").arg(parameters);
    }
    command.args(&config.extra_args);
    Ok(command)
}

fn parameters_argument(parameters: &BTreeMap<String, String>) -> Option<String> {
    if parameters.is_empty() {
        return None;
    }

    Some(
        serde_json::to_string(
            &parameters
                .iter()
                .map(|(key, value)| (key, [value]))
                .collect::<BTreeMap<_, _>>(),
        )
        .expect("string parameters are JSON serializable"),
    )
}

#[cfg(test)]
mod tests {
    use super::parameters_argument;
    use crate::config::ConnectionConfig;
    use std::collections::BTreeMap;

    #[tokio::test]
    async fn readiness_matches_this_sessions_stdout_and_expected_port() {
        async fn capture(script: &str) -> super::SessionFlags {
            let child = tokio::process::Command::new("/bin/sh")
                .args(["-c", script])
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let mut process = super::SessionProcess::capture(child, Some(15432));
            process.child.wait().await.unwrap();
            tokio::time::timeout(std::time::Duration::from_secs(2), async {
                while !process.output_finished() {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            process.sync_output(&mut String::new())
        }
        for script in [
            "printf 'Port 15432 opened for sessionId current.\\n'",
            "printf 'Starting session with SessionId: current\\nPort 15432 opened for sessionId stale.\\n'",
            "printf 'Starting session with SessionId: current\\nPort 11111 opened for sessionId current.\\n'",
            "printf 'Starting session with SessionId: current\\nPort 15432 opened for sessionId current.\\n' >&2",
        ] { assert!(!capture(script).await.ready, "{script}"); }
        assert!(capture("printf 'Starting session with SessionId: current\\nPort 15432 opened for sessionId current.\\n'").await.ready);
    }

    #[tokio::test]
    async fn destination_failure_survives_diagnostic_rotation() {
        let output = std::sync::Arc::new(std::sync::Mutex::new(super::SessionOutput::default()));
        let text = format!(
            "Connection to destination port failed\n{}\n",
            "normal log entry\n".repeat(600)
        );
        super::capture_output(text.as_bytes(), output.clone(), None, false).await;
        let output = output.lock().unwrap();
        assert!(!output.diagnostics.contains("failed"));
        assert!(output.flags.destination_failed);
    }

    #[tokio::test]
    async fn capture_bounds_long_lines_and_redacts_multiline_private_keys() {
        let output = std::sync::Arc::new(std::sync::Mutex::new(super::SessionOutput::default()));
        let text = format!("{}\n-----BEGIN PRIVATE KEY-----\nPRIVATE-CONTENT\n-----END PRIVATE KEY-----\nFinal failure\n", "S".repeat(100_000));
        super::capture_output(text.as_bytes(), output.clone(), None, true).await;
        let output = output.lock().unwrap();
        assert!(output.diagnostics.len() <= super::OUTPUT_LIMIT);
        assert!(!output.diagnostics.contains("PRIVATE-CONTENT"));
        assert!(!output.diagnostics.contains("SSSS"));
        assert!(output.diagnostics.contains("Final failure"));
    }

    #[test]
    fn sanitization_preserves_recovery_errors_but_not_credentials_or_auth_urls() {
        for text in [
            "Authorization: Bearer sensitive",
            "{\"TokenValue\": \"sensitive\"}",
            "AWS_SECRET_ACCESS_KEY=sensitive",
            "Password: sensitive",
            "AKIAIOSFODNN7EXAMPLE",
            "https://example.test/authorize?token=sensitive",
            "https://user:sensitive@example.test/",
        ] {
            let sanitized = super::sanitize_diagnostic(text);
            assert!(!sanitized.contains("sensitive"), "{sanitized}");
            assert!(!sanitized.contains("AKIA"));
        }
        let expired = "Error when retrieving token from sso: Token has expired";
        assert_eq!(super::sanitize_diagnostic(expired), expired);
    }

    #[test]
    fn config_requires_expected_ssm_arguments() {
        let config = ConnectionConfig {
            name: "demo".to_owned(),
            target: "i-123".to_owned(),
            region: Some("us-west-2".to_owned()),
            profile: Some("staging".to_owned()),
            document_name: Some("AWS-StartPortForwardingSession".to_owned()),
            parameters: BTreeMap::from([
                ("localPortNumber".to_owned(), "10022".to_owned()),
                ("portNumber".to_owned(), "22".to_owned()),
            ]),
            extra_args: Vec::new(),
            auto_reconnect: false,
            pinned: false,
        };

        assert_eq!(
            parameters_argument(&config.parameters).as_deref(),
            Some(r#"{"localPortNumber":["10022"],"portNumber":["22"]}"#)
        );
    }
    #[test]
    fn command_preserves_special_characters_and_finder_dependency_paths() {
        let config = ConnectionConfig {
            name: "quoted".into(),
            target: "i-123".into(),
            region: Some("us-west-2".into()),
            profile: Some("work profile".into()),
            document_name: Some("custom-document".into()),
            parameters: BTreeMap::from([("value".into(), "comma, quote\" and space".into())]),
            extra_args: vec!["--endpoint-url".into(), "https://example.test".into()],
            auto_reconnect: false,
            pinned: false,
        };
        let command = super::command_for(&config).unwrap();
        let args = command
            .as_std()
            .get_args()
            .map(|arg| arg.to_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            &args[..4],
            &["--profile", "work profile", "--region", "us-west-2"]
        );
        let parameters = args[args.iter().position(|arg| *arg == "--parameters").unwrap() + 1];
        let json: serde_json::Value = serde_json::from_str(parameters).unwrap();
        assert_eq!(json["value"][0], config.parameters["value"]);
        assert_eq!(
            &args[args.len() - 2..],
            &["--endpoint-url", "https://example.test"]
        );
        let path = command
            .as_std()
            .get_envs()
            .find(|(key, _)| *key == "PATH")
            .unwrap()
            .1
            .unwrap();
        let paths = std::env::split_paths(path).collect::<Vec<_>>();
        assert!(paths.contains(&std::path::PathBuf::from("/opt/homebrew/bin")));
        assert!(paths.contains(&std::path::PathBuf::from("/usr/local/bin")));
    }

    #[tokio::test]
    async fn auto_scaling_target_is_resolved_for_each_session_attempt() {
        use std::{fs, os::unix::fs::PermissionsExt};

        let config: ConnectionConfig = toml::from_str(
            r#"
name = "stage"
target = "asg:service-bear-stage"
profile = "work profile"
region = "ap-northeast-1"
document_name = "AWS-StartPortForwardingSession"
"#,
        )
        .unwrap();
        let directory = std::env::temp_dir().join(format!("ssmux-asg-test-{}", std::process::id()));
        fs::create_dir(&directory).unwrap();
        let aws = directory.join("aws");
        fs::write(
            &aws,
            r#"#!/bin/sh
[ "$1" = --profile ] && [ "$2" = 'work profile' ] &&
    [ "$3" = --region ] && [ "$4" = ap-northeast-1 ] && [ "$5" = ssm ] || exit 2
case "$6" in
    describe-instance-information)
        [ "$7" = --filters ] &&
            [ "$8" = '[{"Key":"tag:aws:autoscaling:groupName","Values":["service-bear-stage"]}]' ] || exit 2
        printf '%s\n' "$DISCOVERY_RESULT" ;;
    start-session)
        [ "$7" = --target ] && [ "$9" = --document-name ] &&
            [ "${10}" = AWS-StartPortForwardingSession ] || exit 2
        printf '%s' "$8" ;;
    *) exit 2 ;;
esac
"#,
        )
        .unwrap();
        fs::set_permissions(&aws, fs::Permissions::from_mode(0o700)).unwrap();

        let mut results = Vec::new();
        for result in [
            r#""i-0123456789abcdef0""#,
            r#""i-0fedcba9876543210""#,
            "null",
        ] {
            results.push(
                super::command_for(&config)
                    .unwrap()
                    .env("PATH", &directory)
                    .env("DISCOVERY_RESULT", result)
                    .output()
                    .await
                    .unwrap(),
            );
        }
        fs::remove_dir_all(directory).unwrap();

        for (output, expected) in results
            .iter()
            .zip(["i-0123456789abcdef0", "i-0fedcba9876543210"])
        {
            assert!(output.status.success(), "{:?}", output);
            assert_eq!(output.stdout, expected.as_bytes());
        }
        assert!(!results[2].status.success());
        assert!(results[2].stdout.is_empty());
        assert!(String::from_utf8_lossy(&results[2].stderr).contains("No SSM Online EC2 instance"));
    }
}
