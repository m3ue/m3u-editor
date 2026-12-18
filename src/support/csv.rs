//! CSV as Filament's importers read it and its exporters write it (RFC 4180, which `League\Csv`
//! follows): fields split on commas, quoted when they hold a comma, quote or line break, with a
//! doubled quote inside quotes.

/// The rows of a CSV file, with a leading byte order mark dropped and blank lines skipped.
pub fn parse(text: &str) -> Vec<Vec<String>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(char) = chars.next() {
        if quoted {
            match char {
                '"' if chars.peek() == Some(&'"') => {
                    chars.next();
                    field.push('"');
                }
                '"' => quoted = false,
                _ => field.push(char),
            }
            continue;
        }
        match char {
            '"' => quoted = true,
            ',' => row.push(std::mem::take(&mut field)),
            '\r' if chars.peek() == Some(&'\n') => {}
            '\n' | '\r' => end_row(&mut rows, &mut row, &mut field),
            _ => field.push(char),
        }
    }
    end_row(&mut rows, &mut row, &mut field);
    rows
}

fn end_row(rows: &mut Vec<Vec<String>>, row: &mut Vec<String>, field: &mut String) {
    row.push(std::mem::take(field));
    let row = std::mem::take(row);
    if !(row.len() == 1 && row[0].is_empty()) {
        rows.push(row);
    }
}

/// A row of a CSV file, ending in a line break.
pub fn line<S: AsRef<str>>(fields: &[S]) -> String {
    let mut line = fields
        .iter()
        .map(|field| {
            let field = field.as_ref();
            if field.contains([',', '"', '\n', '\r']) {
                format!("\"{}\"", field.replace('"', "\"\""))
            } else {
                field.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(",");
    line.push('\n');
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_quoted_fields_and_line_endings() {
        let rows = parse("\u{feff}name,group\r\n\"News, Local\",\"Say \"\"hi\"\"\"\n\nplain,\"two\nlines\"\n");
        assert_eq!(
            rows,
            vec![
                vec!["name", "group"],
                vec!["News, Local", "Say \"hi\""],
                vec!["plain", "two\nlines"],
            ]
        );
    }

    #[test]
    fn quotes_only_what_needs_it() {
        assert_eq!(line(&["a", "b,c", "say \"x\"", ""]), "a,\"b,c\",\"say \"\"x\"\"\",\n");
    }
}
