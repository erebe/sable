//! Format host paths for line-oriented output.

use std::path::Path;

/// Escape controls so a path always stays on one line.
pub(crate) fn one_line(path: &Path) -> String {
    let mut line = String::new();
    for c in path.display().to_string().chars() {
        if c.is_control() {
            line.extend(c.escape_default());
        } else {
            line.push(c);
        }
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_characters_are_escaped_and_others_kept() {
        assert_eq!(one_line(Path::new("/a\nb\tcafé")), r"/a\nb\tcafé");
    }
}
