use harness_agent::config::JobsArgs;
use harness_agent::tool::jobs::{JobCommand, DEFAULT_JOB_TIMEOUT_SECS};

pub fn try_build_jobs_command(args: &JobsArgs) -> Result<JobCommand<'static>, String> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::Config;
    use clap::Parser;
    use harness_agent::config::{JobsArgs, SubCommand};

    fn args(action: &str, id: Option<u64>) -> JobsArgs {
        let mut argv = vec![
            "harness".to_string(),
            "jobs".to_string(),
            action.to_string(),
        ];
        if let Some(id) = id {
            argv.push(id.to_string());
        }
        let config = Config::parse_from(argv);
        let mut config = match config.command {
            Some(SubCommand::Jobs(args)) => args,
            _ => panic!("expected jobs subcommand"),
        };
        if id.is_none() {
            config.id = None;
        }
        config
    }

    #[test]
    fn builds_list_log_wait_and_kill_commands() {
        assert!(matches!(
            try_build_jobs_command(&args("list", None)),
            Ok(JobCommand::List)
        ));
        assert!(matches!(
            try_build_jobs_command(&args("log", Some(3))),
            Ok(JobCommand::Log { id: 3, tail: 4096 })
        ));
        assert!(matches!(
            try_build_jobs_command(&args("wait", Some(7))),
            Ok(JobCommand::Wait {
                id: 7,
                timeout_secs: 3600
            })
        ));
        assert!(matches!(
            try_build_jobs_command(&args("kill", Some(2))),
            Ok(JobCommand::Kill { id: 2 })
        ));
    }

    #[test]
    fn rejects_missing_ids_and_unknown_actions() {
        assert!(try_build_jobs_command(&args("log", None)).is_err());
        assert!(try_build_jobs_command(&args("wait", None)).is_err());
        assert!(try_build_jobs_command(&args("kill", None)).is_err());
        assert!(try_build_jobs_command(&args("mutate", None)).is_err());
    }
}
