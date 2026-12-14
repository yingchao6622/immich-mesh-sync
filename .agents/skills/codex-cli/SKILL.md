---
name: codex-cli
description: Orchestrate the local OpenAI Codex CLI (codex exec / resume) from Antigravity for transparent code reviews and task delegation with explicit model, reasoning effort, follow-up sessions, and human-friendly summaries. Use whenever the user asks to have Codex review code, double-check changes, investigate a bug, or implement a delegated task locally.
---

# Local Codex CLI Orchestration

Use the locally installed official OpenAI `codex` CLI (`codex exec`) to delegate code reviews or bounded implementation tasks, while keeping Antigravity as the architect, verifier, and sole user-facing communicator.

## 1. Pre-flight Check

Before invoking Codex for the first time in a session, verify the CLI is installed:

```bash
codex --version
```

- If `codex` is missing, instruct the user to install it (`npm install -g @openai/codex` or `brew install codex`) and run `codex login`.
- If a run fails with an authentication error, ask the user to run `codex login` (or `codex login --device-auth` in headless terminals).
- Never use deprecated flags (`--full-auto`) or the removed `codex mcp-server` subcommand.

## 2. Role Division

- **Antigravity (You)**: Technical lead and the user's only communication interface. Scope tasks, choose model/reasoning effort, inspect diffs, run build/test checks, filter out false positives, and summarize everything in plain, natural language.
- **Codex CLI**: Behind-the-scenes specialist for second-opinion code review (concurrency, ownership/lifetimes, edge cases, security, subtle logic bugs) or bounded implementation tasks.

## 3. Core Invocation Patterns

Always run Codex non-interactively with `codex exec`. Pass `-m <model>` and `-c model_reasoning_effort="<level>"` (`low` | `medium` | `high` | `xhigh`) whenever the user specifies a model or reasoning level, or when the task warrants deeper reasoning.

### A. Read-Only Code Review / Investigation (Default)

Use `--sandbox read-only` so Codex cannot modify files:

```bash
codex exec --sandbox read-only \
  -c model_reasoning_effort="high" \
  --json \
  -o /tmp/codex-last-message.md \
  "<Prompt specifying exact files/diff/focus areas and asking for concrete file:line evidence>"
```

- If the user asks to use a specific model, add `-m <model>`.
- For pure git diff reviews, you may also use `codex exec review --uncommitted` or `codex exec review --base <branch>`.
- Read `/tmp/codex-last-message.md` (and inspect the JSONL stream if needed) to capture both the findings and the `thread_id` / `session_id`.

### B. Delegated Coding Task (Write Mode)

Only use `--sandbox workspace-write` when the user wants Codex to edit code:

```bash
codex exec --sandbox workspace-write \
  -c model_reasoning_effort="high" \
  --json \
  -o /tmp/codex-last-message.md \
  "<Self-contained task brief: goal, target files, constraints, and verification commands>"
```

- For larger or riskier edits, add `--worktree` (or create a dedicated git branch first) so changes stay isolated until verified.
- After Codex finishes, **always** inspect `git diff` and run the repository's verification commands (e.g., `cargo check`, `cargo test`, `cargo clippy` for Rust projects) yourself before reporting completion.

### C. Follow-Up in the Same Session

To challenge a finding, ask why Codex made a judgment, or request targeted fixes without losing context, resume the exact session:

```bash
codex exec resume <SESSION_ID> "<follow-up question or refinement instruction>"
```

## 4. Processing Output & Reporting to the User

**Never dump Codex's raw, dry, verbose output directly to the user.**

1. Independently verify every Codex finding against the actual code and tests.
2. If the user asked you to fix valid issues, fix them directly and re-run tests.
3. Present a concise, plain-language summary ("说人话"):
   - **真正有价值的问题**：用大白话说明问题、风险及已采取的修复（或建议方案）；
   - **误报 / 过度吹毛求疵**：一句话说明为何忽略；
   - **本次执行信息**：简短列出所用模型/推理强度与 `SESSION_ID`（方便随时追问）；
   - **需要用户拍板的事项**：如有设计或行为取舍，清晰列出选项。
