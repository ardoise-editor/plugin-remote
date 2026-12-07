//! What is here and what the machine has, as one text with the marks of a
//! conflict: the editor shows it block by block.

use similar::{ChangeTag, TextDiff};

/// The text with each block that is not the same on both sides between
/// marks; none if one of them is no text, or holds such marks itself.
pub fn marked(mine: &[u8], theirs: &[u8], my_name: &str, their_name: &str) -> Option<String> {
    let (mine, theirs) = (std::str::from_utf8(mine), std::str::from_utf8(theirs));
    let (mine, theirs) = (mine.ok()?, theirs.ok()?);
    let marks = ["<<<<<<<", "=======", ">>>>>>>"];
    let holds = |text: &str| text.lines().any(|l| marks.iter().any(|m| l.starts_with(m)));
    if holds(mine) || holds(theirs) {
        return None;
    }
    let mut out = String::new();
    let (mut left, mut right) = (String::new(), String::new());
    let close = |out: &mut String, left: &mut String, right: &mut String| {
        if !(left.is_empty() && right.is_empty()) {
            out.push_str(&format!(
                "<<<<<<< {my_name}\n{left}=======\n{right}>>>>>>> {their_name}\n"
            ));
            left.clear();
            right.clear();
        }
    };
    let diff = TextDiff::from_lines(mine, theirs);
    for change in diff.iter_all_changes() {
        // The last line may have no end: a mark follows it.
        let line = change.value();
        let end = if line.ends_with('\n') { "" } else { "\n" };
        match change.tag() {
            ChangeTag::Delete => left.push_str(&format!("{line}{end}")),
            ChangeTag::Insert => right.push_str(&format!("{line}{end}")),
            ChangeTag::Equal => {
                close(&mut out, &mut left, &mut right);
                out.push_str(line);
            }
        }
    }
    close(&mut out, &mut left, &mut right);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::marked;

    #[test]
    fn the_blocks_that_differ_are_between_marks() {
        let both = |a: &str, b: &str| marked(a.as_bytes(), b.as_bytes(), "Mine", "box");
        assert_eq!(
            both("a\nb\nc\n", "a\nB\nc\nd").unwrap(),
            "a\n<<<<<<< Mine\nb\n=======\nB\n>>>>>>> box\nc\n<<<<<<< Mine\n=======\nd\n>>>>>>> box\n"
        );
        assert_eq!(both("a\n<<<<<<< x\n", "a\n"), None);
        assert_eq!(marked(b"a", &[0xff, 0], "Mine", "box"), None);
    }
}
