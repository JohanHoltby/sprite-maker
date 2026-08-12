//! Headless entry point for Sprite Studio.
//!
//! Reuses the same prompt composition and Codex arguments as the desktop app so
//! CLI output cannot drift from what the GUI produces. No database, no Tauri
//! events: the workspace on disk is the whole result.

use crate::{
    models::GenerationOptions,
    providers::{codex_arguments, current_provider_environment_path, find_executable},
    sprite_harness::studio_prompt,
    workspace::initialize_workspace,
};
use std::{
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    process::{Command, Stdio},
};

const HELP: &str = r#"Sprite Studio (headless)

USAGE:
    sprite-maker generate --workspace <DIR> --prompt <TEXT> [OPTIONS]
    sprite-maker help

REQUIRED:
    --workspace <DIR>     Workspace directory. Created and scaffolded if absent.
    --prompt <TEXT>       What to create, e.g. "a small green slime"

OPTIONS:
    --command <NAME>      sprite | animate | character | effect | pack
    --width <N>           Canvas width  (8-512)
    --height <N>          Canvas height (8-512)
    --frames <N>          Frame count   (1-32)
    --fps <N>             Playback rate (1-60)
    --quality <NAME>      low | mid | high | custom   (default: custom)
    --model <NAME>        Codex model slug
    --effort <NAME>       minimal | low | medium | high | xhigh | max
    --print-prompt        Compose and print the prompt, then exit. Does not
                          launch an agent and writes nothing.

STYLE REFERENCES:
    --reference <PATH>    Attach an image as a real visual input. Repeatable,
                          max 5 (the Codex provider's limit). Reuse the same
                          reference across runs to hold one art style.
    --reference-category <NAME>
                          Role of the references that follow. Repeatable and
                          positional: each --reference-category applies to every
                          later --reference until the next one. Default
                          art_style. One of: character_appearance, clothing,
                          face, weapon, pose, art_style, environment, palette,
                          animation, vfx, anatomy, lighting, other.

Size flags are only sent when at least one is given; otherwise the harness
infers them, matching the desktop app's behaviour with no profile selected.
"#;

struct Options {
    workspace: Option<String>,
    prompt: Option<String>,
    command: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    frames: Option<u32>,
    fps: Option<u32>,
    quality: String,
    model: Option<String>,
    effort: Option<String>,
    print_prompt: bool,
    references: Vec<Reference>,
}

/// A reference image plus the role it plays, mirroring what the desktop app
/// stores per reference and feeds into the prompt.
struct Reference {
    path: PathBuf,
    category: String,
}

/// Same roles the desktop app accepts, so a CLI run cannot describe a reference
/// in terms the harness has never seen.
const REFERENCE_CATEGORIES: &[&str] = &[
    "character_appearance",
    "clothing",
    "face",
    "weapon",
    "pose",
    "art_style",
    "environment",
    "palette",
    "animation",
    "vfx",
    "anatomy",
    "lighting",
    "other",
];

/// The Codex provider's declared `maximum_reference_images`.
const MAX_REFERENCES: usize = 5;

impl Default for Options {
    fn default() -> Self {
        Self {
            workspace: None,
            prompt: None,
            command: None,
            width: None,
            height: None,
            frames: None,
            fps: None,
            quality: "custom".into(),
            model: None,
            effort: None,
            print_prompt: false,
            references: Vec::new(),
        }
    }
}

/// Returns `true` when the process ran as a CLI and the caller must not start
/// the desktop app. Unrecognised arguments fall through to the GUI so that
/// launching from Explorer or a shortcut keeps working.
pub fn try_run_cli() -> bool {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    match arguments.first().map(String::as_str) {
        Some("generate") => {
            if let Err(error) = generate(&arguments[1..]) {
                eprintln!("error: {error}");
                std::process::exit(1);
            }
            true
        }
        Some("help") | Some("--help") | Some("-h") => {
            println!("{HELP}");
            true
        }
        _ => false,
    }
}

fn parse(arguments: &[String]) -> Result<Options, String> {
    let mut options = Options::default();
    let mut category = "art_style".to_string();
    let mut index = 0;
    while index < arguments.len() {
        let flag = arguments[index].as_str();
        if flag == "--print-prompt" {
            options.print_prompt = true;
            index += 1;
            continue;
        }
        let value = arguments
            .get(index + 1)
            .ok_or_else(|| format!("{flag} expects a value"))?;
        let number = |name: &str| -> Result<u32, String> {
            value
                .parse::<u32>()
                .map_err(|_| format!("{name} expects a whole number, got {value:?}"))
        };
        match flag {
            "--workspace" => options.workspace = Some(value.clone()),
            "--prompt" => options.prompt = Some(value.clone()),
            "--command" => options.command = Some(value.clone()),
            "--quality" => options.quality = value.clone(),
            "--model" => options.model = Some(value.clone()),
            "--effort" => options.effort = Some(value.clone()),
            "--width" => options.width = Some(number("--width")?),
            "--height" => options.height = Some(number("--height")?),
            "--frames" => options.frames = Some(number("--frames")?),
            "--fps" => options.fps = Some(number("--fps")?),
            "--reference-category" => {
                if !REFERENCE_CATEGORIES.contains(&value.as_str()) {
                    return Err(format!(
                        "unsupported --reference-category {value:?}\nexpected one of: {}",
                        REFERENCE_CATEGORIES.join(", ")
                    ));
                }
                category = value.clone();
            }
            "--reference" => options.references.push(Reference {
                path: PathBuf::from(value),
                category: category.clone(),
            }),
            other => return Err(format!("unknown argument {other:?}\n\n{HELP}")),
        }
        index += 2;
    }
    Ok(options)
}

fn generate(arguments: &[String]) -> Result<(), String> {
    let options = parse(arguments)?;
    let workspace = options
        .workspace
        .clone()
        .ok_or_else(|| "--workspace is required".to_string())?;
    let prompt = options
        .prompt
        .clone()
        .ok_or_else(|| "--prompt is required".to_string())?;

    // Same validation the IPC layer applies, so the CLI cannot reach states the
    // desktop app rejects.
    if let Some(command) = options.command.as_deref() {
        if !matches!(
            command,
            "animate" | "sprite" | "character" | "effect" | "pack"
        ) {
            return Err(format!("unsupported --command {command:?}"));
        }
    }

    let root = PathBuf::from(&workspace);
    std::fs::create_dir_all(&root).map_err(|error| format!("could not create workspace: {error}"))?;
    let root = root
        .canonicalize()
        .map_err(|error| format!("could not resolve workspace: {error}"))?;
    initialize_workspace(&root).map_err(|error| format!("workspace setup failed: {error}"))?;

    let (reference_context, reference_paths) = resolve_references(&options.references)?;

    let generation = build_generation(&options)?;
    let composed = studio_prompt(
        &prompt,
        (!reference_context.is_empty()).then_some(reference_context.as_str()),
        generation.as_ref(),
        options.command.as_deref(),
    );

    if options.print_prompt {
        println!("{composed}");
        return Ok(());
    }

    let executable = find_executable("codex").ok_or_else(|| {
        "Codex CLI was not found on PATH. Install it, then run from a shell where `codex` resolves."
            .to_string()
    })?;

    eprintln!("workspace : {}", root.display());
    eprintln!("codex     : {}", executable.display());
    if let Some(generation) = &generation {
        eprintln!(
            "canvas    : {}x{}, {} frame(s) @ {} fps",
            generation.width, generation.height, generation.frames, generation.fps
        );
    }
    for reference in &options.references {
        eprintln!(
            "reference : [{}] {}",
            reference.category,
            reference.path.display()
        );
    }
    eprintln!("---");

    run_codex(&executable, &root, &composed, &options, &reference_paths)
}

/// `canonicalize` returns verbatim paths (`\\?\C:\...`) on Windows, which many
/// tools reject when handed back as an argument. Strip the prefix when the path
/// is a plain drive path that does not need it.
fn plain_path(path: &std::path::Path) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") => PathBuf::from(rest),
        _ => path.to_path_buf(),
    }
}

/// Validate every reference up front and build the same context block the
/// desktop app sends, so an agent inspecting the prompt sees identical wording.
/// Returns the block and the absolute paths to attach as `--image`.
fn resolve_references(references: &[Reference]) -> Result<(String, Vec<String>), String> {
    if references.is_empty() {
        return Ok((String::new(), Vec::new()));
    }
    if references.len() > MAX_REFERENCES {
        return Err(format!(
            "at most {MAX_REFERENCES} references are supported, got {}",
            references.len()
        ));
    }
    let mut lines = Vec::new();
    let mut paths = Vec::new();
    for reference in references {
        let path = plain_path(&reference.path.canonicalize().map_err(|error| {
            format!(
                "reference {} could not be read: {error}",
                reference.path.display()
            )
        })?);
        if !path.is_file() {
            return Err(format!("reference {} is not a file", path.display()));
        }
        let image = image::open(&path)
            .map_err(|error| format!("reference {} is not a usable image: {error}", path.display()))?;
        let name = path
            .file_stem()
            .and_then(|value| value.to_str())
            .unwrap_or("reference");
        lines.push(format!(
            "- {} [{}]: {} — {}x{}",
            name,
            reference.category,
            path.display(),
            image.width(),
            image.height()
        ));
        paths.push(path.to_string_lossy().into_owned());
    }
    // Wording mirrors references::prompt_context so CLI and GUI runs steer the
    // harness identically.
    let text = format!(
        "ACTIVE REFERENCE IMAGES (ATTACHED AS REAL IMAGE INPUTS)\nBefore planning, drawing, masking, or rigging, visually inspect every attached image. Report only what is actually visible: subject/object type, facing direction, silhouette, canvas occupancy, transparent bounds, articulated parts, likely joints/pivots, contact points, overlaps, and any ambiguity. Never infer anatomy from the filename or user wording. Base masks and pivots on observed pixel boundaries, and preserve the requested identity/style/pose roles. Do not copy protected characters or brands.\n{}",
        lines.join("\n")
    );
    Ok((text, paths))
}

/// Only build a profile when the caller supplied at least one dimension. A
/// partial profile still has to satisfy the desktop app's ranges.
fn build_generation(options: &Options) -> Result<Option<GenerationOptions>, String> {
    if options.width.is_none()
        && options.height.is_none()
        && options.frames.is_none()
        && options.fps.is_none()
    {
        return Ok(None);
    }
    let frames = options.frames.unwrap_or(1);
    let generation = GenerationOptions {
        quality: options.quality.clone(),
        width: options.width.unwrap_or(64),
        height: options.height.unwrap_or(64),
        frames,
        fps: options.fps.unwrap_or(12),
        frame_mode: "fixed".into(),
        min_frames: 1,
        max_frames: frames.max(1),
        allow_interpolation: true,
        allow_auto_adjust: true,
    };
    if !matches!(generation.quality.as_str(), "low" | "mid" | "high" | "custom") {
        return Err(format!("unsupported --quality {:?}", generation.quality));
    }
    if !(8..=512).contains(&generation.width) || !(8..=512).contains(&generation.height) {
        return Err("--width and --height must be between 8 and 512".into());
    }
    if !(1..=32).contains(&generation.frames) {
        return Err("--frames must be between 1 and 32".into());
    }
    if !(1..=60).contains(&generation.fps) {
        return Err("--fps must be between 1 and 60".into());
    }
    Ok(Some(generation))
}

fn run_codex(
    executable: &std::path::Path,
    workspace: &std::path::Path,
    prompt: &str,
    options: &Options,
    reference_paths: &[String],
) -> Result<(), String> {
    let arguments = codex_arguments(
        None,
        options.model.as_deref(),
        options.effort.as_deref(),
        reference_paths,
    );
    let mut child = Command::new(executable)
        .args(&arguments)
        .env("PATH", current_provider_environment_path())
        .current_dir(workspace)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|error| format!("could not start Codex: {error}"))?;

    child
        .stdin
        .take()
        .ok_or_else(|| "Codex stdin was unavailable".to_string())?
        .write_all(prompt.as_bytes())
        .map_err(|error| format!("could not send the prompt: {error}"))?;

    if let Some(stdout) = child.stdout.take() {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let (text, activity, _) = crate::providers::parse_codex_line(&line);
            if let Some(activity) = activity {
                eprintln!("  · {activity}");
            }
            if let Some(text) = text {
                println!("{text}");
            }
        }
    }

    let status = child
        .wait()
        .map_err(|error| format!("Codex did not exit cleanly: {error}"))?;
    if !status.success() {
        return Err(format!("Codex exited with status {status}"));
    }
    Ok(())
}
