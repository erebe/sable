# Sable glossary

- **Command**: a nonempty program name followed by zero or more arguments. No string may contain a NUL byte. Empty arguments after the program are valid. A hook is a list of commands: an empty list means no work, not an empty command.
- **Partial**: a reusable piece of a launch profile in `profile.d/partials/NAME.yaml`, merged into the profiles that `import` it when a sandbox is created. It holds only the fields that combine (`import`, `env`, `inherit_env`, `layout.hide`, `layout.extra`, `hooks`), has no `match_name` and is never selected on its own.
