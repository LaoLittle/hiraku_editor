use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

fn print_usage(bin: &str) {
    eprintln!(
        "Usage: {bin} [OPTIONS] [PROJECT_DIR]\n\
         \n\
         Options:\n\
           -p, --project-dir <DIR>    Open the Hiraku project directory containing settings.hson\n\
           -s, --open-script <PATH>   Open a specific script relative to the project directory\n\
           -h, --help                 Print this help message"
    );
}

struct CliArgs {
    project_dir: Option<PathBuf>,
    open_script: Option<String>,
}

fn parse_cli_args() -> Result<CliArgs, (i32, String)> {
    let mut args = std::env::args_os();
    let bin = args
        .next()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "hiraku-editor".to_string());

    let mut project_dir: Option<PathBuf> = None;
    let mut open_script: Option<String> = None;

    while let Some(arg) = args.next() {
        let s = arg.to_string_lossy();
        if s == "-h" || s == "--help" {
            print_usage(&bin);
            return Err((0, String::new()));
        } else if s == "--project-dir" || s == "-p" {
            let Some(val) = args.next() else {
                return Err((2, format!("error: `{s}` requires a directory path")));
            };
            project_dir = Some(PathBuf::from(val));
        } else if let Some(val) = s.strip_prefix("--project-dir=") {
            project_dir = Some(PathBuf::from(val));
        } else if s == "--open-script" || s == "-s" {
            let Some(val) = args.next() else {
                return Err((2, format!("error: `{s}` requires a script path")));
            };
            open_script = Some(val.to_string_lossy().into_owned());
        } else if let Some(val) = s.strip_prefix("--open-script=") {
            open_script = Some(val.to_string());
        } else if s.starts_with('-') {
            return Err((2, format!("error: unknown option `{s}`")));
        } else if project_dir.is_none() {
            project_dir = Some(PathBuf::from(OsString::from(arg)));
        } else {
            return Err((2, format!("error: unexpected positional argument `{s}`")));
        }
    }

    if let Some(dir) = project_dir {
        if !dir.is_dir() {
            return Err((
                1,
                format!("error: project directory does not exist: {}", dir.display()),
            ));
        }
        let abs = std::fs::canonicalize(&dir).unwrap_or(dir);
        return Ok(CliArgs {
            project_dir: Some(abs),
            open_script,
        });
    }

    Ok(CliArgs {
        project_dir: None,
        open_script,
    })
}

fn main() -> ExitCode {
    let cli = match parse_cli_args() {
        Ok(cli) => cli,
        Err((code, msg)) => {
            if !msg.is_empty() {
                eprintln!("{msg}");
            }
            return ExitCode::from(code as u8);
        }
    };
    let project_dir = cli
        .project_dir
        .unwrap_or_else(hiraku_editor::default_demo_project_dir);

    match hiraku_editor::run_editor_with_script(project_dir, cli.open_script) {
        bevy::prelude::AppExit::Success => ExitCode::SUCCESS,
        bevy::prelude::AppExit::Error(code) => ExitCode::from(code.get()),
    }
}
