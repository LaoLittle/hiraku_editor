//! Structured Command List model extracted from real Hiraku `.hks` AST + comments.
//!
//! `.hks` source text always remains the single source of truth; each [`CommandItem`]
//! keeps its exact byte span so Inspector edits modify source text losslessly and
//! compose cleanly with undo/redo and formatting.

use std::ops::Range;

use hiraku_script::ast::{BinaryOp, Expr, ExprKind, Stmt};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CommandKind {
    Comment,
    Dialogue,
    Background,
    Character,
    Audio,
    Choice,
    ChoiceOption,
    Wait,
    Navigate,
    Variable,
    Ui,
    ControlFlow,
    Raw,
}

impl CommandKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Comment => "Comment",
            Self::Dialogue => "Dialogue",
            Self::Background => "Background",
            Self::Character => "Character",
            Self::Audio => "Audio",
            Self::Choice => "Choice",
            Self::ChoiceOption => "Choice Option",
            Self::Wait => "Wait",
            Self::Navigate => "Navigate",
            Self::Variable => "Variable",
            Self::Ui => "UI / Printer",
            Self::ControlFlow => "Control Flow",
            Self::Raw => "Script Statement",
        }
    }

    pub fn badge(self) -> &'static str {
        match self {
            Self::Comment => "//",
            Self::Dialogue => "TXT",
            Self::Background => "BG",
            Self::Character => "CHR",
            Self::Audio => "AUD",
            Self::Choice => "OPT",
            Self::ChoiceOption => "->",
            Self::Wait => "WAIT",
            Self::Navigate => "GOTO",
            Self::Variable => "VAR",
            Self::Ui => "UI",
            Self::ControlFlow => "IF",
            Self::Raw => "HKS",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandFields {
    Comment {
        text: String,
    },
    Dialogue {
        speaker: String,
        text: String,
    },
    Background {
        asset: String,
        transition: String,
        duration: String,
    },
    Character {
        name: String,
        pose: String,
        slot: String,
        duration: String,
    },
    Audio {
        kind: String,
        track: String,
        duration: String,
    },
    Choice {
        prompt: String,
    },
    ChoiceOption {
        label: String,
        enable: String,
        params: String,
    },
    Wait {
        duration: String,
    },
    Navigate {
        is_call: bool,
        target: String,
        reset: String,
    },
    Variable {
        mutable: bool,
        name: String,
        expr: String,
    },
    Raw {
        code: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandItem {
    pub id: usize,
    pub indent: usize,
    pub kind: CommandKind,
    pub span: Range<usize>,
    pub line: usize,
    pub summary: String,
    pub raw_source: String,
    pub fields: CommandFields,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NewCommandPreset {
    Dialogue,
    Background,
    Character,
    Audio,
    Choice,
    Wait,
    Navigate,
    Variable,
    Comment,
}

impl NewCommandPreset {
    pub const ALL: [Self; 9] = [
        Self::Dialogue,
        Self::Background,
        Self::Character,
        Self::Audio,
        Self::Choice,
        Self::Wait,
        Self::Navigate,
        Self::Variable,
        Self::Comment,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Dialogue => "Dialogue",
            Self::Background => "Background",
            Self::Character => "Character",
            Self::Audio => "BGM Audio",
            Self::Choice => "Choice Block",
            Self::Wait => "Wait / Delay",
            Self::Navigate => "Goto Script",
            Self::Variable => "Variable",
            Self::Comment => "Comment",
        }
    }

    pub fn snippet(self) -> &'static str {
        match self {
            Self::Dialogue => "\"Speaker\": \"New dialogue line.\"",
            Self::Background => "bg(\"bg/default\").time(500ms)",
            Self::Character => "char(\"Hero\").pose(\"neutral\").show().time(300ms)",
            Self::Audio => "bgm(\"theme\").time(500ms)",
            Self::Choice => {
                "choice {\n    option(\"Option A\") {\n        \"Narrator\": \"You chose A.\"\n    }\n    option(\"Option B\") {\n        \"Narrator\": \"You chose B.\"\n    }\n}"
            }
            Self::Wait => "delay().time(500ms).await()",
            Self::Navigate => "story.goto(\"entry.hks\")",
            Self::Variable => "let flag = true",
            Self::Comment => "// Note",
        }
    }
}

/// Precomputed byte offsets of every line start for $O(\log L)$ line-number lookups.
struct LineIndex {
    starts: Vec<usize>,
}

impl LineIndex {
    fn new(source: &str) -> Self {
        let mut starts = vec![0usize];
        for (i, &b) in source.as_bytes().iter().enumerate() {
            if b == b'\n' {
                starts.push(i + 1);
            }
        }
        Self { starts }
    }

    fn line_at(&self, byte_offset: usize) -> usize {
        self.starts.partition_point(|&s| s <= byte_offset).max(1)
    }
}

/// Parses a `.hks` script into a flattened, indented Command List combining
/// AST statements and standalone `//` comments in source order.
pub fn parse_command_list(source: &str) -> (Vec<CommandItem>, Option<String>) {
    let line_idx = LineIndex::new(source);
    let mut items = Vec::new();
    let comments = collect_comment_items(source, &line_idx);

    let parse_error = match hiraku_script::parse_program(source) {
        Ok(program) => {
            for stmt in &program.statements {
                collect_stmt(source, &line_idx, stmt, 0, &mut items);
            }
            None
        }
        Err(errors) => {
            let msg = errors
                .into_iter()
                .map(|e| format!("{}..{}: {}", e.span.start, e.span.end, e.message))
                .collect::<Vec<_>>()
                .join("\n");
            // Fall back to line-based raw items so the user can still inspect & fix broken scripts.
            let mut offset = 0;
            for line_text in source.split_inclusive('\n') {
                let trimmed = line_text.trim();
                let start = offset + line_text.find(trimmed).unwrap_or(0);
                let end = start + trimmed.len();
                if !trimmed.is_empty() && !trimmed.starts_with("//") {
                    items.push(CommandItem {
                        id: 0,
                        indent: leading_indent_level(line_text),
                        kind: CommandKind::Raw,
                        span: start..end,
                        line: line_idx.line_at(start),
                        summary: trimmed.to_string(),
                        raw_source: trimmed.to_string(),
                        fields: CommandFields::Raw {
                            code: trimmed.to_string(),
                        },
                    });
                }
                offset += line_text.len();
            }
            Some(msg)
        }
    };

    items.extend(comments);
    items.sort_by_key(|item| (item.span.start, item.indent));
    for (idx, item) in items.iter_mut().enumerate() {
        item.id = idx;
    }

    (items, parse_error)
}

fn collect_comment_items(source: &str, line_idx: &LineIndex) -> Vec<CommandItem> {
    let mut out = Vec::new();
    let mut offset = 0;
    for raw_line in source.split_inclusive('\n') {
        let trimmed = raw_line.trim();
        if let Some(body) = trimmed.strip_prefix("//") {
            let rel = raw_line.find("//").unwrap_or(0);
            let start = offset + rel;
            let end = start + trimmed.len();
            let text = body.trim().to_string();
            out.push(CommandItem {
                id: 0,
                indent: leading_indent_level(raw_line),
                kind: CommandKind::Comment,
                span: start..end,
                line: line_idx.line_at(start),
                summary: text.clone(),
                raw_source: trimmed.to_string(),
                fields: CommandFields::Comment { text },
            });
        }
        offset += raw_line.len();
    }
    out
}

fn collect_stmt(
    source: &str,
    line_idx: &LineIndex,
    stmt: &Stmt,
    indent: usize,
    out: &mut Vec<CommandItem>,
) {
    match stmt {
        Stmt::Expr(expr) => collect_expr_stmt(source, line_idx, expr, indent, out),
        Stmt::Let {
            mutable,
            name,
            value,
            span,
            ..
        } => {
            let val_src = slice(source, value.span.start..value.span.end);
            let kw = if *mutable { "var" } else { "let" };
            let val_summary = collapse_single_line(&val_src);
            out.push(CommandItem {
                id: 0,
                indent,
                kind: CommandKind::Variable,
                span: span.start..span.end,
                line: line_idx.line_at(span.start),
                summary: format!("{kw} {name} = {val_summary}"),
                raw_source: slice(source, span.start..span.end),
                fields: CommandFields::Variable {
                    mutable: *mutable,
                    name: name.clone(),
                    expr: val_src,
                },
            });
            // If RHS is a `par { ... }` call, also expose nested commands.
            if let ExprKind::Call {
                trailing_block: Some(block),
                ..
            } = &value.kind
            {
                for child in &block.statements {
                    collect_stmt(source, line_idx, child, indent + 1, out);
                }
            }
        }
        Stmt::Assign {
            target,
            value,
            span,
        } => {
            let target_src = slice(source, target.span.start..target.span.end);
            let val_src = slice(source, value.span.start..value.span.end);
            let val_summary = collapse_single_line(&val_src);
            out.push(CommandItem {
                id: 0,
                indent,
                kind: CommandKind::Variable,
                span: span.start..span.end,
                line: line_idx.line_at(span.start),
                summary: format!("{target_src} = {val_summary}"),
                raw_source: slice(source, span.start..span.end),
                fields: CommandFields::Variable {
                    mutable: true,
                    name: target_src,
                    expr: val_src,
                },
            });
        }
        Stmt::If {
            condition,
            then_block,
            else_block,
            span,
        } => {
            let cond_src = slice(source, condition.span.start..condition.span.end);
            out.push(CommandItem {
                id: 0,
                indent,
                kind: CommandKind::ControlFlow,
                span: span.start..span.end,
                line: line_idx.line_at(span.start),
                summary: format!("if {cond_src}"),
                raw_source: slice(source, span.start..span.end),
                fields: CommandFields::Raw {
                    code: slice(source, span.start..span.end),
                },
            });
            for child in &then_block.statements {
                collect_stmt(source, line_idx, child, indent + 1, out);
            }
            if let Some(else_blk) = else_block {
                for child in &else_blk.statements {
                    collect_stmt(source, line_idx, child, indent + 1, out);
                }
            }
        }
        Stmt::While {
            condition,
            body,
            span,
        } => {
            let cond_src = slice(source, condition.span.start..condition.span.end);
            out.push(CommandItem {
                id: 0,
                indent,
                kind: CommandKind::ControlFlow,
                span: span.start..span.end,
                line: line_idx.line_at(span.start),
                summary: format!("while {cond_src}"),
                raw_source: slice(source, span.start..span.end),
                fields: CommandFields::Raw {
                    code: slice(source, span.start..span.end),
                },
            });
            for child in &body.statements {
                collect_stmt(source, line_idx, child, indent + 1, out);
            }
        }
        Stmt::Function {
            name, body, span, ..
        } => {
            out.push(CommandItem {
                id: 0,
                indent,
                kind: CommandKind::ControlFlow,
                span: span.start..span.end,
                line: line_idx.line_at(span.start),
                summary: format!("fn {name}(...)"),
                raw_source: slice(source, span.start..span.end),
                fields: CommandFields::Raw {
                    code: slice(source, span.start..span.end),
                },
            });
            for child in &body.statements {
                collect_stmt(source, line_idx, child, indent + 1, out);
            }
        }
        other => {
            let span = stmt_span(other);
            let raw = slice(source, span.clone());
            let first_line = raw.lines().next().unwrap_or("").trim().to_string();
            out.push(CommandItem {
                id: 0,
                indent,
                kind: CommandKind::Raw,
                span: span.clone(),
                line: line_idx.line_at(span.start),
                summary: first_line,
                raw_source: raw.clone(),
                fields: CommandFields::Raw { code: raw },
            });
        }
    }
}

fn collect_expr_stmt(
    source: &str,
    line_idx: &LineIndex,
    expr: &Expr,
    indent: usize,
    out: &mut Vec<CommandItem>,
) {
    let span = expr.span.start..expr.span.end;
    let raw = slice(source, span.clone());

    // 1. Dialogue: `"Speaker": "Text"` or `actor: "Text"` or standalone `"Narration"`
    if let ExprKind::Binary {
        left,
        op: BinaryOp::Colon,
        right,
    } = &expr.kind
    {
        let speaker = expr_as_string(left).unwrap_or_else(|| slice(source, left.span.start..left.span.end));
        let text = expr_as_string(right).unwrap_or_else(|| slice(source, right.span.start..right.span.end));
        let summary = if speaker.is_empty() {
            text.clone()
        } else {
            format!("{speaker}: {text}")
        };
        out.push(CommandItem {
            id: 0,
            indent,
            kind: CommandKind::Dialogue,
            span,
            line: line_idx.line_at(expr.span.start),
            summary,
            raw_source: raw,
            fields: CommandFields::Dialogue { speaker, text },
        });
        return;
    }

    if let ExprKind::String { value, .. } = &expr.kind {
        out.push(CommandItem {
            id: 0,
            indent,
            kind: CommandKind::Dialogue,
            span,
            line: line_idx.line_at(expr.span.start),
            summary: value.clone(),
            raw_source: raw,
            fields: CommandFields::Dialogue {
                speaker: String::new(),
                text: value.clone(),
            },
        });
        return;
    }

    // 2. Choice block (`choice { ... }` or `choice("Prompt") { ... }`)
    //    and ChoiceOption (`option("Label") { ... }`, optionally chained with `.enable(cond)` / `.params(val)`).
    if let ExprKind::Call {
        callee,
        arguments,
        trailing_block: Some(block),
        ..
    } = &expr.kind
        && callee_name(callee) == "choice"
    {
        let prompt = arguments
            .first()
            .and_then(|a| expr_as_string(&a.value))
            .unwrap_or_default();
        let summary = if prompt.is_empty() {
            format!("choice ({} options)", block.statements.len())
        } else {
            format!("choice \"{prompt}\"")
        };
        out.push(CommandItem {
            id: 0,
            indent,
            kind: CommandKind::Choice,
            span,
            line: line_idx.line_at(expr.span.start),
            summary,
            raw_source: raw,
            fields: CommandFields::Choice { prompt },
        });
        for child in &block.statements {
            collect_stmt(source, line_idx, child, indent + 1, out);
        }
        return;
    }

    if let Some((root_args, opt_block, modifiers)) = extract_option_chain(expr) {
        let label = root_args
            .first()
            .and_then(|a| expr_as_string(&a.value))
            .unwrap_or_else(|| "Option".to_string());
        let enable = find_chain_arg_text(source, &modifiers, "enable");
        let params = find_chain_arg_text(source, &modifiers, "params");
        let mut summary = format!("option \"{label}\"");
        if !enable.is_empty() {
            summary.push_str(&format!("  if:{enable}"));
        }
        out.push(CommandItem {
            id: 0,
            indent,
            kind: CommandKind::ChoiceOption,
            span,
            line: line_idx.line_at(expr.span.start),
            summary,
            raw_source: raw,
            fields: CommandFields::ChoiceOption {
                label,
                enable,
                params,
            },
        });
        if let Some(block) = opt_block {
            for child in &block.statements {
                collect_stmt(source, line_idx, child, indent + 1, out);
            }
        }
        return;
    }

    // 3. Fluent call chains (`bg(...).time(...)`, `char(...).pose(...)`, `bgm(...)`, `delay().time(...)`, `story.goto(...)`)
    let chain = flatten_call_chain(expr);
    if let Some((root_name, root_args)) = chain.first() {
        match root_name.as_str() {
            "say" | "sayLine" | "presentDialogue" => {
                let speaker = root_args
                    .first()
                    .and_then(|a| expr_as_string(&a.value))
                    .unwrap_or_default();
                let text = root_args
                    .get(1)
                    .and_then(|a| expr_as_string(&a.value))
                    .unwrap_or_default();
                let summary = if speaker.is_empty() {
                    text.clone()
                } else {
                    format!("{speaker}: {text}")
                };
                out.push(CommandItem {
                    id: 0,
                    indent,
                    kind: CommandKind::Dialogue,
                    span,
                    line: line_idx.line_at(expr.span.start),
                    summary,
                    raw_source: raw,
                    fields: CommandFields::Dialogue { speaker, text },
                });
                return;
            }
            "bg" => {
                let asset = root_args
                    .first()
                    .and_then(|a| expr_as_string(&a.value))
                    .unwrap_or_default();
                let transition = find_chain_arg_text(source, &chain, "transition");
                let duration = find_chain_arg_text(source, &chain, "time");
                let has_advanced_chain = chain
                    .iter()
                    .skip(1)
                    .any(|(m, _)| m != "transition" && m != "time");
                let mut summary = format!("back {asset}");
                if !transition.is_empty() {
                    summary.push_str(&format!(" ({transition})"));
                }
                if !duration.is_empty() {
                    summary.push_str(&format!(" time:{duration}"));
                }
                out.push(CommandItem {
                    id: 0,
                    indent,
                    kind: CommandKind::Background,
                    span,
                    line: line_idx.line_at(expr.span.start),
                    summary,
                    raw_source: raw.clone(),
                    fields: if has_advanced_chain {
                        CommandFields::Raw { code: raw }
                    } else {
                        CommandFields::Background {
                            asset,
                            transition,
                            duration,
                        }
                    },
                });
                return;
            }
            "scene.picture" => {
                let slot = root_args
                    .first()
                    .and_then(|a| expr_as_string(&a.value))
                    .unwrap_or_default();
                let asset = root_args
                    .get(1)
                    .and_then(|a| expr_as_string(&a.value))
                    .unwrap_or_default();
                let summary = if asset.is_empty() {
                    format!("picture {slot}")
                } else {
                    format!("picture {slot} \"{asset}\"")
                };
                out.push(CommandItem {
                    id: 0,
                    indent,
                    kind: CommandKind::Background,
                    span,
                    line: line_idx.line_at(expr.span.start),
                    summary,
                    raw_source: raw.clone(),
                    fields: CommandFields::Raw { code: raw },
                });
                return;
            }
            "char" | "scene.hideCharacters" => {
                let name = root_args
                    .first()
                    .and_then(|a| expr_as_string(&a.value))
                    .unwrap_or_else(|| {
                        if root_name == "scene.hideCharacters" {
                            "ALL (hide)".to_string()
                        } else {
                            String::new()
                        }
                    });
                let pose = find_chain_arg_string(&chain, "pose");
                let slot = find_chain_arg_text(source, &chain, "at");
                let duration = find_chain_arg_text(source, &chain, "time");
                let has_advanced_chain = root_name == "scene.hideCharacters"
                    || chain
                        .iter()
                        .skip(1)
                        .any(|(m, _)| m != "pose" && m != "at" && m != "time");
                let mut summary = if root_name == "scene.hideCharacters" {
                    "hideChars".to_string()
                } else {
                    format!("char {name}")
                };
                if !pose.is_empty() {
                    summary.push_str(&format!(".{pose}"));
                }
                if !slot.is_empty() {
                    summary.push_str(&format!(" at:{slot}"));
                }
                if !duration.is_empty() {
                    summary.push_str(&format!(" time:{duration}"));
                }
                out.push(CommandItem {
                    id: 0,
                    indent,
                    kind: CommandKind::Character,
                    span,
                    line: line_idx.line_at(expr.span.start),
                    summary,
                    raw_source: raw.clone(),
                    fields: if has_advanced_chain {
                        CommandFields::Raw { code: raw }
                    } else {
                        CommandFields::Character {
                            name,
                            pose,
                            slot,
                            duration,
                        }
                    },
                });
                return;
            }
            "bgm" | "sfx" | "voice" | "audio.stop" => {
                let track = root_args
                    .first()
                    .and_then(|a| expr_as_string(&a.value))
                    .or_else(|| {
                        root_args
                            .first()
                            .map(|a| slice(source, a.value.span.start..a.value.span.end))
                    })
                    .unwrap_or_default();
                let duration = find_chain_arg_text(source, &chain, "time");
                let has_advanced_chain = chain.iter().skip(1).any(|(m, _)| m != "time");
                let mut summary = format!("{root_name} {track}");
                if !duration.is_empty() {
                    summary.push_str(&format!(" time:{duration}"));
                }
                out.push(CommandItem {
                    id: 0,
                    indent,
                    kind: CommandKind::Audio,
                    span,
                    line: line_idx.line_at(expr.span.start),
                    summary,
                    raw_source: raw.clone(),
                    fields: if has_advanced_chain {
                        CommandFields::Raw { code: raw }
                    } else {
                        CommandFields::Audio {
                            kind: root_name.clone(),
                            track,
                            duration,
                        }
                    },
                });
                return;
            }
            "delay" => {
                let duration = find_chain_arg_text(source, &chain, "time");
                out.push(CommandItem {
                    id: 0,
                    indent,
                    kind: CommandKind::Wait,
                    span,
                    line: line_idx.line_at(expr.span.start),
                    summary: format!("wait {}", if duration.is_empty() { "0s" } else { &duration }),
                    raw_source: raw,
                    fields: CommandFields::Wait { duration },
                });
                return;
            }
            "story.goto" | "story.call" => {
                let is_call = root_name == "story.call";
                let target = root_args
                    .first()
                    .and_then(|a| expr_as_string(&a.value))
                    .unwrap_or_default();
                let reset = root_args
                    .get(1)
                    .map(|a| slice(source, a.value.span.start..a.value.span.end))
                    .unwrap_or_default();
                let verb = if is_call { "call" } else { "goto" };
                out.push(CommandItem {
                    id: 0,
                    indent,
                    kind: CommandKind::Navigate,
                    span,
                    line: line_idx.line_at(expr.span.start),
                    summary: format!("{verb} {target}"),
                    raw_source: raw,
                    fields: CommandFields::Navigate {
                        is_call,
                        target,
                        reset,
                    },
                });
                return;
            }
            name if name.starts_with("ui.") || name.starts_with("printer.") => {
                let first_line = raw.lines().next().unwrap_or("").trim().to_string();
                out.push(CommandItem {
                    id: 0,
                    indent,
                    kind: CommandKind::Ui,
                    span,
                    line: line_idx.line_at(expr.span.start),
                    summary: first_line,
                    raw_source: raw.clone(),
                    fields: CommandFields::Raw { code: raw },
                });
                return;
            }
            _ => {}
        }
    }

    let first_line = raw.lines().next().unwrap_or("").trim().to_string();
    let is_block_call = matches!(
        &expr.kind,
        ExprKind::Call {
            trailing_block: Some(_),
            ..
        }
    );
    out.push(CommandItem {
        id: 0,
        indent,
        kind: if is_block_call {
            CommandKind::ControlFlow
        } else {
            CommandKind::Raw
        },
        span,
        line: line_idx.line_at(expr.span.start),
        summary: first_line,
        raw_source: raw.clone(),
        fields: CommandFields::Raw { code: raw },
    });
    if let ExprKind::Call {
        trailing_block: Some(block),
        ..
    } = &expr.kind
    {
        for child in &block.statements {
            collect_stmt(source, line_idx, child, indent + 1, out);
        }
    }
}

/// Generates updated `.hks` code for a single command and splices it into `source`
/// at `item.span`.
pub fn apply_command_edit(source: &str, item: &CommandItem, fields: &CommandFields) -> Option<String> {
    if item.span.start > item.span.end || item.span.end > source.len() {
        return None;
    }

    let replacement = match fields {
        CommandFields::Comment { text } => {
            let clean = text.replace('\n', " ");
            format!("// {clean}")
        }
        CommandFields::Dialogue { speaker, text } => {
            let esc_text = escape_hks_string(text);
            if speaker.trim().is_empty() {
                format!("\"{esc_text}\"")
            } else {
                let esc_speaker = escape_hks_string(speaker.trim());
                format!("\"{esc_speaker}\": \"{esc_text}\"")
            }
        }
        CommandFields::Background {
            asset,
            transition,
            duration,
        } => {
            let mut s = format!("bg(\"{}\")", escape_hks_string(asset.trim()));
            if !transition.trim().is_empty() {
                s.push_str(&format!(".transition({})", transition.trim()));
            }
            if !duration.trim().is_empty() {
                s.push_str(&format!(".time({})", duration.trim()));
            }
            s
        }
        CommandFields::Character {
            name,
            pose,
            slot,
            duration,
        } => {
            let mut s = format!("char(\"{}\")", escape_hks_string(name.trim()));
            if !pose.trim().is_empty() {
                s.push_str(&format!(".pose(\"{}\")", escape_hks_string(pose.trim())));
            }
            if !slot.trim().is_empty() {
                s.push_str(&format!(".at({})", slot.trim()));
            }
            if !duration.trim().is_empty() {
                s.push_str(&format!(".time({})", duration.trim()));
            }
            s
        }
        CommandFields::Audio {
            kind,
            track,
            duration,
        } => {
            let fn_name = match kind.trim() {
                "sfx" => "sfx",
                "voice" => "voice",
                "audio.stop" => "audio.stop",
                _ => "bgm",
            };
            let mut s = if fn_name == "audio.stop" && track.trim().starts_with('.') {
                format!("audio.stop({})", track.trim())
            } else {
                format!("{fn_name}(\"{}\")", escape_hks_string(track.trim()))
            };
            if !duration.trim().is_empty() {
                s.push_str(&format!(".time({})", duration.trim()));
            }
            s
        }
        CommandFields::Choice { prompt } => {
            let old = &source[item.span.clone()];
            let body = old
                .find('{')
                .map(|pos| &old[pos..])
                .unwrap_or("{}");
            if prompt.trim().is_empty() {
                format!("choice {body}")
            } else {
                format!("choice(\"{}\") {body}", escape_hks_string(prompt.trim()))
            }
        }
        CommandFields::ChoiceOption {
            label,
            enable,
            params,
        } => {
            // Preserve the option's `{ ... }` body while updating label, `.enable(...)`, and `.params(...)`.
            let old = &source[item.span.clone()];
            let body = extract_balanced_brace_slice(old).unwrap_or("{}");
            let mut s = format!("option(\"{}\") {body}", escape_hks_string(label));
            if !enable.trim().is_empty() {
                s.push_str(&format!(".enable({})", enable.trim()));
            }
            if !params.trim().is_empty() {
                s.push_str(&format!(".params({})", params.trim()));
            }
            s
        }
        CommandFields::Wait { duration } => {
            let dur = if duration.trim().is_empty() {
                "500ms"
            } else {
                duration.trim()
            };
            format!("delay().time({dur}).await()")
        }
        CommandFields::Navigate {
            is_call,
            target,
            reset,
        } => {
            let fn_name = if *is_call { "story.call" } else { "story.goto" };
            if reset.trim().is_empty() {
                format!("{fn_name}(\"{}\")", escape_hks_string(target.trim()))
            } else {
                format!(
                    "{fn_name}(\"{}\", {})",
                    escape_hks_string(target.trim()),
                    reset.trim()
                )
            }
        }
        CommandFields::Variable {
            mutable,
            name,
            expr,
        } => {
            let kw = if *mutable { "var" } else { "let" };
            format!("{kw} {} = {}", name.trim(), expr.trim())
        }
        CommandFields::Raw { code } => code.clone(),
    };

    let mut out = String::with_capacity(source.len() + replacement.len());
    out.push_str(&source[..item.span.start]);
    out.push_str(&replacement);
    out.push_str(&source[item.span.end..]);
    Some(out)
}

/// Inserts a new command snippet right after `after_item` (or at the end of the file).
pub fn insert_command_after(
    source: &str,
    after_item: Option<&CommandItem>,
    preset: NewCommandPreset,
) -> String {
    let snippet = preset.snippet();
    let Some(item) = after_item else {
        let mut out = source.to_string();
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(snippet);
        out.push('\n');
        return out;
    };

    let line_end = source[item.span.end..]
        .find('\n')
        .map(|i| item.span.end + i + 1)
        .unwrap_or(source.len());
    let indent_str = "    ".repeat(item.indent);
    let indented = snippet
        .lines()
        .map(|l| format!("{indent_str}{l}"))
        .collect::<Vec<_>>()
        .join("\n");

    let mut out = String::with_capacity(source.len() + indented.len() + 2);
    out.push_str(&source[..line_end]);
    if line_end == source.len() && !source.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(&indented);
    out.push('\n');
    out.push_str(&source[line_end..]);
    out
}

/// Inserts a new `option("New Option") { ... }` inside a selected `choice` block,
/// or directly after a selected `option` sibling inside its parent `choice` block.
pub fn insert_option_into_choice(
    source: &str,
    items: &[CommandItem],
    selected_idx: usize,
) -> Option<String> {
    let item = items.get(selected_idx)?;
    match item.kind {
        CommandKind::Choice => {
            let body_snippet = "option(\"New Option\") {\n    \"Narrator\": \"Branch dialogue.\"\n}";
            insert_snippet_into_block(source, item, body_snippet)
        }
        CommandKind::ChoiceOption => {
            let line_end = source[item.span.end..]
                .find('\n')
                .map(|i| item.span.end + i + 1)
                .unwrap_or(source.len());
            let indent_str = "    ".repeat(item.indent);
            let snippet = format!(
                "{indent_str}option(\"New Option\") {{\n{indent_str}    \"Narrator\": \"Branch dialogue.\"\n{indent_str}}}\n"
            );
            let mut out = String::with_capacity(source.len() + snippet.len() + 2);
            out.push_str(&source[..line_end]);
            if line_end == source.len() && !source.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(&snippet);
            out.push_str(&source[line_end..]);
            Some(out)
        }
        _ => None,
    }
}

/// Inserts a new command preset inside the `{ ... }` body of a block command (such as `ChoiceOption`).
pub fn insert_command_into_block(
    source: &str,
    item: &CommandItem,
    preset: NewCommandPreset,
) -> Option<String> {
    insert_snippet_into_block(source, item, preset.snippet())
}

fn insert_snippet_into_block(
    source: &str,
    item: &CommandItem,
    snippet: &str,
) -> Option<String> {
    if item.span.start > item.span.end || item.span.end > source.len() {
        return None;
    }
    let slice_text = &source[item.span.clone()];
    let open_rel = slice_text.find('{')?;
    let close_rel = find_matching_brace(slice_text, open_rel)?;
    let close_abs = item.span.start + close_rel;
    let insert_pos = source[..close_abs]
        .rfind('\n')
        .map(|i| i + 1)
        .unwrap_or(close_abs);
    let inner_indent = "    ".repeat(item.indent + 1);
    let indented = snippet
        .lines()
        .map(|l| format!("{inner_indent}{l}"))
        .collect::<Vec<_>>()
        .join("\n");

    let mut out = String::with_capacity(source.len() + indented.len() + 4);
    if insert_pos <= item.span.start + open_rel {
        // Single-line `{}` block: expand into multi-line block.
        let outer_indent = "    ".repeat(item.indent);
        out.push_str(&source[..item.span.start + open_rel + 1]);
        out.push('\n');
        out.push_str(&indented);
        out.push('\n');
        out.push_str(&outer_indent);
        out.push_str(&source[close_abs..]);
    } else {
        out.push_str(&source[..insert_pos]);
        out.push_str(&indented);
        out.push('\n');
        out.push_str(&source[insert_pos..]);
    }
    Some(out)
}

/// Deletes `item`'s line(s) from `source`.
pub fn delete_command(source: &str, item: &CommandItem) -> Option<String> {
    if item.span.start > item.span.end || item.span.end > source.len() {
        return None;
    }
    let line_start = source[..item.span.start]
        .rfind('\n')
        .map(|i| i + 1)
        .unwrap_or(0);
    let line_end = source[item.span.end..]
        .find('\n')
        .map(|i| item.span.end + i + 1)
        .unwrap_or(source.len());
    let mut out = String::with_capacity(source.len());
    out.push_str(&source[..line_start]);
    out.push_str(&source[line_end..]);
    Some(out)
}

/// Swaps a top-level command with its adjacent top-level neighbor (`delta = -1` or `+1`).
pub fn move_top_level_command(
    source: &str,
    items: &[CommandItem],
    selected_idx: usize,
    delta: isize,
) -> Option<(String, usize)> {
    let selected = items.get(selected_idx)?;
    if selected.indent != 0 {
        return None;
    }
    let top_indices: Vec<usize> = items
        .iter()
        .enumerate()
        .filter(|(_, it)| it.indent == 0)
        .map(|(i, _)| i)
        .collect();
    let pos = top_indices.iter().position(|&i| i == selected_idx)?;
    let target_pos: usize = (pos as isize + delta).try_into().ok()?;
    let neighbor_idx = *top_indices.get(target_pos)?;

    let (first_idx, second_idx) = if selected_idx < neighbor_idx {
        (selected_idx, neighbor_idx)
    } else {
        (neighbor_idx, selected_idx)
    };

    let r1 = full_lines_range(source, &items[first_idx].span);
    let r2 = full_lines_range(source, &items[second_idx].span);
    if r1.end > r2.start {
        return None;
    }

    let first_text = &source[r1.clone()];
    let between = &source[r1.end..r2.start];
    let second_text = &source[r2.clone()];

    let mut out = String::with_capacity(source.len() + 2);
    out.push_str(&source[..r1.start]);
    out.push_str(second_text);
    if !second_text.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(between);
    out.push_str(first_text);
    out.push_str(&source[r2.end..]);

    Some((out, neighbor_idx))
}

fn full_lines_range(source: &str, span: &Range<usize>) -> Range<usize> {
    let start = source[..span.start].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let end = source[span.end..]
        .find('\n')
        .map(|i| span.end + i + 1)
        .unwrap_or(source.len());
    start..end
}

fn escape_hks_string(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

fn slice(source: &str, range: Range<usize>) -> String {
    source
        .get(range)
        .unwrap_or("")
        .trim()
        .to_string()
}

/// Collapses multi-line expressions (such as `par { ... }`) into a compact single-line summary.
fn collapse_single_line(text: &str) -> String {
    let mut first = text.lines().next().unwrap_or("").trim().to_string();
    if text.contains('\n') {
        if first.ends_with('{') {
            first.push_str(" ... }");
        } else {
            first.push_str(" ...");
        }
    }
    first
}

fn leading_indent_level(line: &str) -> usize {
    let spaces = line
        .bytes()
        .take_while(|&b| b == b' ' || b == b'\t')
        .map(|b| if b == b'\t' { 4 } else { 1 })
        .sum::<usize>();
    spaces / 4
}

fn expr_as_string(expr: &Expr) -> Option<String> {
    match &expr.kind {
        ExprKind::String { value, .. } => Some(value.clone()),
        _ => None,
    }
}

fn callee_name(expr: &Expr) -> String {
    match &expr.kind {
        ExprKind::Ident(name) => name.clone(),
        ExprKind::Member { object, name } => {
            let prefix = callee_name(object);
            if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}.{name}")
            }
        }
        _ => String::new(),
    }
}

fn extract_option_chain<'a>(
    expr: &'a Expr,
) -> Option<(
    &'a [hiraku_script::ast::Argument],
    Option<&'a hiraku_script::ast::Block>,
    Vec<(String, &'a [hiraku_script::ast::Argument])>,
)> {
    let mut modifiers = Vec::new();
    let mut cur = expr;
    while let ExprKind::Call {
        callee,
        arguments,
        trailing_block,
        ..
    } = &cur.kind
    {
        match &callee.kind {
            ExprKind::Ident(name) if name == "option" => {
                modifiers.reverse();
                return Some((arguments.as_slice(), trailing_block.as_ref(), modifiers));
            }
            ExprKind::Member { object, name } if matches!(object.kind, ExprKind::Call { .. }) => {
                modifiers.push((name.clone(), arguments.as_slice()));
                cur = object;
            }
            _ => return None,
        }
    }
    None
}

fn find_matching_brace(s: &str, open_idx: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut depth = 0usize;
    let mut in_str = false;
    let mut escape = false;
    for (idx, &b) in bytes.iter().enumerate().skip(open_idx) {
        if in_str {
            if escape {
                escape = false;
            } else if b == b'\\' {
                escape = true;
            } else if b == b'"' {
                in_str = false;
            }
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'{' => depth += 1,
            b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(idx);
                }
            }
            _ => {}
        }
    }
    None
}

fn extract_balanced_brace_slice(s: &str) -> Option<&str> {
    let open = s.find('{')?;
    let close = find_matching_brace(s, open)?;
    Some(&s[open..=close])
}

fn flatten_call_chain<'a>(expr: &'a Expr) -> Vec<(String, &'a [hiraku_script::ast::Argument])> {
    let mut chain = Vec::new();
    let mut cur = expr;
    while let ExprKind::Call {
        callee, arguments, ..
    } = &cur.kind
    {
        match &callee.kind {
            ExprKind::Member { object, name } => {
                // If `object` is another Call, it's a fluent method chain; otherwise it's `ns.fn(...)`.
                if matches!(object.kind, ExprKind::Call { .. }) {
                    chain.push((name.clone(), arguments.as_slice()));
                    cur = object;
                } else {
                    chain.push((callee_name(callee), arguments.as_slice()));
                    break;
                }
            }
            _ => {
                chain.push((callee_name(callee), arguments.as_slice()));
                break;
            }
        }
    }
    chain.reverse();
    chain
}

fn find_chain_arg_text(
    source: &str,
    chain: &[(String, &[hiraku_script::ast::Argument])],
    method: &str,
) -> String {
    chain
        .iter()
        .find(|(m, _)| m == method)
        .and_then(|(_, args)| args.first())
        .map(|a| slice(source, a.value.span.start..a.value.span.end))
        .unwrap_or_default()
}

fn find_chain_arg_string(
    chain: &[(String, &[hiraku_script::ast::Argument])],
    method: &str,
) -> String {
    chain
        .iter()
        .find(|(m, _)| m == method)
        .and_then(|(_, args)| args.first())
        .and_then(|a| expr_as_string(&a.value))
        .unwrap_or_default()
}

fn stmt_span(stmt: &Stmt) -> Range<usize> {
    match stmt {
        Stmt::Return { span, .. }
        | Stmt::Property { span, .. }
        | Stmt::Extend { span, .. }
        | Stmt::Protocol { span, .. }
        | Stmt::Import { span, .. }
        | Stmt::Enum { span, .. }
        | Stmt::Struct { span, .. }
        | Stmt::TypeAlias { span, .. }
        | Stmt::Function { span, .. }
        | Stmt::Let { span, .. }
        | Stmt::Global { span, .. }
        | Stmt::Assign { span, .. }
        | Stmt::If { span, .. }
        | Stmt::While { span, .. } => span.start..span.end,
        Stmt::Expr(e) => e.span.start..e.span.end,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dialogue_choice_and_navigation_with_indentation() {
        let src = r#"// Intro comment
"Hero": "Hello world!"
choice {
    option("Go A") {
        story.goto("route_a/day1.hks")
    }
    option("Go B") {
        delay().time(500ms).await()
    }
}
"#;
        let (items, err) = parse_command_list(src);
        assert!(err.is_none(), "unexpected parse error: {err:?}");
        assert_eq!(items[0].kind, CommandKind::Comment);
        assert_eq!(items[1].kind, CommandKind::Dialogue);
        assert_eq!(items[2].kind, CommandKind::Choice);
        assert_eq!(items[3].kind, CommandKind::ChoiceOption);
        assert_eq!(items[3].indent, 1);
        assert_eq!(items[4].kind, CommandKind::Navigate);
        assert_eq!(items[4].indent, 2);
        assert_eq!(items[5].kind, CommandKind::ChoiceOption);
        assert_eq!(items[6].kind, CommandKind::Wait);
        assert_eq!(items[6].indent, 2);
    }

    #[test]
    fn lossless_dialogue_edit_updates_exact_span() {
        let src = "\"Hero\": \"Old line\"\ndelay().time(500ms).await()\n";
        let (items, _) = parse_command_list(src);
        let updated = apply_command_edit(
            src,
            &items[0],
            &CommandFields::Dialogue {
                speaker: "Guide".into(),
                text: "New line".into(),
            },
        )
        .unwrap();
        assert_eq!(
            updated,
            "\"Guide\": \"New line\"\ndelay().time(500ms).await()\n"
        );
    }

    #[test]
    fn choice_and_chained_option_roundtrip_and_insert_option() {
        let src = r#"choice("Pick a door") {
    option("Secret Door") {
        story.call("secret_route.hks")
    }.enable(g_clearedA && g_clearedB)
}
"#;
        let (items, err) = parse_command_list(src);
        assert!(err.is_none(), "unexpected parse error: {err:?}");
        assert_eq!(items[0].kind, CommandKind::Choice);
        assert_eq!(
            items[0].fields,
            CommandFields::Choice {
                prompt: "Pick a door".into()
            }
        );
        assert_eq!(items[1].kind, CommandKind::ChoiceOption);
        assert_eq!(
            items[1].fields,
            CommandFields::ChoiceOption {
                label: "Secret Door".into(),
                enable: "g_clearedA && g_clearedB".into(),
                params: String::new(),
            }
        );
        assert_eq!(items[2].kind, CommandKind::Navigate);
        assert_eq!(items[2].indent, 2);

        let edited = apply_command_edit(
            src,
            &items[1],
            &CommandFields::ChoiceOption {
                label: "True Door".into(),
                enable: "g_unlocked".into(),
                params: "{ slot: 1 }".into(),
            },
        )
        .unwrap();
        assert!(edited.contains("option(\"True Door\") {"));
        assert!(edited.contains(".enable(g_unlocked).params({ slot: 1 })"));
        assert!(edited.contains("story.call(\"secret_route.hks\")"));

        let added = insert_option_into_choice(&edited, &parse_command_list(&edited).0, 0).unwrap();
        let (items_after, err_after) = parse_command_list(&added);
        assert!(err_after.is_none(), "inserted option should parse cleanly: {err_after:?}");
        let option_count = items_after
            .iter()
            .filter(|i| i.kind == CommandKind::ChoiceOption)
            .count();
        assert_eq!(option_count, 2);
    }
}
