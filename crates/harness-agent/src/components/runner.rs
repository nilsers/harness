use std::collections::HashSet;
use std::path::Path;

use anyhow::{anyhow, bail, Result};

use crate::debug_log;
use crate::tool::{execute_bash_with_options, BashExecOptions};

use super::filters::{apply_filter, FilterSpec};
use super::{shell_quote, ComponentRegistry, FILTER_RAW_CAPTURE_BYTES};

#[derive(Debug, Clone)]
pub struct ComponentRunResult {
    pub exit_code: i32,
    pub output: String,
}

pub async fn run_component(
    registry: &ComponentRegistry,
    name: &str,
    extra_args: &[String],
    raw_mode: bool,
    workdir: &Path,
    default_timeout: u64,
    max_output_bytes: usize,
) -> Result<ComponentRunResult> {
    let mut visiting = HashSet::new();
    debug_log::log(
        "component.run",
        &format!("name={name} extra_args={extra_args:?} raw_mode={raw_mode}"),
    );
    let result = run_component_inner(
        registry,
        name,
        extra_args,
        raw_mode,
        workdir,
        default_timeout,
        max_output_bytes,
        &mut visiting,
    )
    .await;
    if let Ok(ref res) = result {
        debug_log::log_block(
            "component.result",
            &format!("name={name} exit_code={}", res.exit_code),
            &res.output,
        );
    }
    result
}

#[allow(clippy::too_many_arguments)]
async fn run_component_inner(
    registry: &ComponentRegistry,
    name: &str,
    extra_args: &[String],
    raw_mode: bool,
    workdir: &Path,
    default_timeout: u64,
    max_output_bytes: usize,
    visiting: &mut HashSet<String>,
) -> Result<ComponentRunResult> {
    let spec = registry.get(name).ok_or_else(|| {
        let available: Vec<&str> = registry.list().iter().map(|c| c.name.as_str()).collect();
        if available.is_empty() {
            anyhow!(
                "Unknown component '{name}'. No components are configured (create .harness/components.json or .harness/bin/<script>)."
            )
        } else {
            anyhow!(
                "Unknown component '{name}'. Available components: {}",
                available.join(", ")
            )
        }
    })?;

    if !visiting.insert(name.to_string()) {
        bail!("Cyclic component dependency detected involving '{name}'.");
    }

    let mut combined_output = String::new();

    for dep in &spec.depends {
        let dep_res = Box::pin(run_component_inner(
            registry,
            dep,
            &[],
            raw_mode,
            workdir,
            default_timeout,
            max_output_bytes,
            visiting,
        ))
        .await?;
        if !dep_res.output.is_empty() {
            combined_output.push_str(&format!("=== {dep} ===\n"));
            combined_output.push_str(&dep_res.output);
            if !combined_output.ends_with('\n') {
                combined_output.push('\n');
            }
        }
        if dep_res.exit_code != 0 {
            visiting.remove(name);
            return Ok(ComponentRunResult {
                exit_code: dep_res.exit_code,
                output: combined_output,
            });
        }
    }

    if let Some(ref base_cmd) = spec.command {
        let full_cmd = if extra_args.is_empty() {
            base_cmd.clone()
        } else {
            let quoted: Vec<String> = extra_args.iter().map(|a| shell_quote(a)).collect();
            format!("{base_cmd} {}", quoted.join(" "))
        };

        let timeout = spec.timeout_secs.unwrap_or(default_timeout);
        let effective_filter = match &spec.filter {
            FilterSpec::None => registry
                .match_filter_for_command(&full_cmd)
                .unwrap_or(FilterSpec::None),
            f => f.clone(),
        };
        let has_filter = !raw_mode && !matches!(effective_filter, FilterSpec::None);
        let capture_limit = if has_filter {
            max_output_bytes.max(FILTER_RAW_CAPTURE_BYTES)
        } else {
            max_output_bytes
        };

        let opts = BashExecOptions {
            timeout_secs: timeout,
            max_output_bytes: capture_limit,
            extra_path_dirs: registry.extra_path_dirs().to_vec(),
            chunk_tx: None,
            jobs_dir: None,
            kill_process_group_on_drop: true,
            promote_on_timeout: false,
            cancel: None,
        };
        let tool_out = execute_bash_with_options(&full_cmd, workdir, opts).await?;

        let exit_code = if tool_out.timed_out {
            124
        } else {
            tool_out.exit_code.unwrap_or(1)
        };

        let rendered = if raw_mode {
            tool_out.format_for_llm()
        } else {
            let filtered = apply_filter(
                &effective_filter,
                &full_cmd,
                &tool_out,
                max_output_bytes,
                workdir,
            )
            .await;
            filtered.llm_text
        };

        combined_output.push_str(&rendered);
        if !combined_output.ends_with('\n') {
            combined_output.push('\n');
        }

        visiting.remove(name);
        return Ok(ComponentRunResult {
            exit_code,
            output: combined_output,
        });
    }

    visiting.remove(name);
    Ok(ComponentRunResult {
        exit_code: 0,
        output: combined_output,
    })
}
