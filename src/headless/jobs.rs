//! `harness jobs` argument handling.

use crate::tool::jobs::{JobCommand, DEFAULT_JOB_TIMEOUT_SECS};

pub fn try_build_jobs_command(
    args: &crate::config::JobsArgs,
) -> Result<JobCommand<'static>, String> {
    let action = args.action.trim().to_ascii_lowercase();
    match action.as_str() {
        "list" => Ok(JobCommand::List),
        "log" => args
            .id
            .map(|id| JobCommand::Log {
                id,
                tail: args.tail.clamp(1, 1024 * 1024),
            })
            .ok_or_else(|| {
                "Missing job id for `harness jobs log <id>`.\nUsage: harness jobs <list|log|wait|kill> [id]"
                    .to_string()
            }),
        "wait" => args
            .id
            .map(|id| JobCommand::Wait {
                id,
                timeout_secs: args.timeout.unwrap_or(DEFAULT_JOB_TIMEOUT_SECS),
            })
            .ok_or_else(|| {
                "Missing job id for `harness jobs wait <id>`.\nUsage: harness jobs <list|log|wait|kill> [id]"
                    .to_string()
            }),
        "kill" => args
            .id
            .map(|id| JobCommand::Kill { id })
            .ok_or_else(|| {
                "Missing job id for `harness jobs kill <id>`.\nUsage: harness jobs <list|log|wait|kill> [id]"
                    .to_string()
            }),
        other => Err(format!(
            "Unknown jobs action '{other}'.\nUsage: harness jobs <list|log|wait|kill> [id]"
        )),
    }
}

#[allow(clippy::needless_pass_by_value)]
pub fn build_jobs_command(args: &crate::config::JobsArgs) -> JobCommand<'static> {
    try_build_jobs_command(args).unwrap_or(JobCommand::Parse {
        raw: "harness jobs list",
    })
}
