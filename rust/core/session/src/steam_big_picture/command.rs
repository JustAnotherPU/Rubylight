//! Commands of an app that do nothing but open or close Steam Big Picture.
//!
//! Players write them in many ways: the bare link, `steam.exe -gamepadui`, or either behind the
//! shell's `start`. A command that does anything else too, or that isn't understood, is neither.
use super::{CLOSE_URI, OPEN_URI};

/// Whether `command` opens Big Picture and nothing else.
pub fn opens(command: &str) -> bool {
    let opener = |word: &String| matches!(word.as_str(), OPEN_URI | "-bigpicture" | "-gamepadui");
    // An option with a value of its own leaves a word that is no option, such as a game's id.
    let harmless = |word: &String| {
        word.starts_with('-') && !matches!(word.as_str(), "-applaunch" | "-shutdown")
    };
    steams_words(command).is_some_and(|words| {
        words.iter().any(opener) && words.iter().all(|word| opener(word) || harmless(word))
    })
}

/// Whether `command` closes Big Picture and nothing else. It starts a Steam that doesn't run.
pub fn closes(command: &str) -> bool {
    // `-silent` and the like only change how it starts.
    let option = |word: &String| {
        word.starts_with('-')
            && !matches!(
                word.as_str(),
                "-applaunch" | "-shutdown" | "-bigpicture" | "-gamepadui"
            )
    };
    steams_words(command).is_some_and(|words| {
        words.iter().any(|word| word == CLOSE_URI)
            && words.iter().all(|word| word == CLOSE_URI || option(word))
    })
}

/// A POSIX shell's `command` with every step that only closes Big Picture replaced by `:`, which
/// does nothing. `None` where there is no such step, or none that is understood.
pub fn without_close(command: &str) -> Option<String> {
    let mut found = false;
    let mut rest = String::new();
    for (step, separator) in steps(command) {
        let step = match without_close_in_step(step) {
            Some(without) => {
                found = true;
                let end = &step[step.trim_end().len()..];
                format!(
                    "{}{without}{end}",
                    &step[..step.len() - step.trim_start().len()]
                )
            }
            None => step.to_owned(),
        };
        rest.push_str(&step);
        rest.push_str(separator);
    }
    found.then_some(rest)
}
fn without_close_in_step(step: &str) -> Option<String> {
    let step = step.trim();
    if closes(without_redirections(step)) {
        return Some(":".into());
    }
    // `sh -c '...'`: the same inside of the quotes.
    let (shell, inner) = step.split_once(" -c ")?;
    let inner = inner.trim();
    let quote = inner.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    let inside = inner[1..].strip_suffix(quote)?;
    let shells = ["sh", "bash", "dash", "zsh"];
    let name = shell.split_whitespace().next_back()?.rsplit('/').next()?;
    if !shells.contains(&name) || inside.contains([quote, '\\']) {
        return None;
    }
    Some(format!(
        "{shell} -c {quote}{}{quote}",
        without_close(inside)?
    ))
}

/// The steps of a shell's command with what separates each from the next.
fn steps(command: &str) -> Vec<(&str, &str)> {
    let (mut found, mut start, mut quote, mut before) = (vec![], 0, None, ' ');
    let mut chars = command.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        let next = chars.peek().map(|&(_, next)| next);
        match c {
            '\\' if quote != Some('\'') => {
                chars.next();
            }
            _ if quote == Some(c) => quote = None,
            _ if quote.is_some() => {}
            '"' | '\'' => quote = Some(c),
            // `2>&1`, `&>file` and `>|file` belong to their step.
            '&' if before == '>' || before == '<' || next == Some('>') => {}
            '|' if before == '>' => {}
            '&' | '|' | ';' | '\n' => {
                let mut end = at + 1;
                if next == Some(c) {
                    chars.next();
                    end += 1;
                }
                found.push((&command[start..at], &command[at..end]));
                start = end;
            }
            _ => {}
        }
        before = c;
    }
    found.push((&command[start..], ""));
    found
}

/// `step` up to where it sends its output or takes its input. What comes behind that must be
/// redirections too.
fn without_redirections(step: &str) -> &str {
    let Some(at) = step.find(['<', '>']) else {
        return step;
    };
    let head = step[..at].trim_end_matches(|c: char| c.is_ascii_digit() || c == '&');
    let mut target = false;
    for word in step[head.len()..].split_whitespace() {
        let redirects = word.contains(['<', '>']);
        if !redirects && !target {
            return step;
        }
        target = redirects && word.ends_with(['<', '>']);
    }
    head
}

/// What `command` passes to Steam, in lower case, or `None` where it runs anything else.
fn steams_words(command: &str) -> Option<Vec<String>> {
    // More than one command, or a shell's own language.
    if command.contains(['&', '|', ';', '<', '>', '^', '`', '\n', '\r']) || command.contains("$(") {
        return None;
    }
    let mut words = words(&command.to_ascii_lowercase());
    loop {
        // `DISPLAY=:0 steam ...`
        let variables = words
            .iter()
            .take_while(|word| {
                word.split_once('=').is_some_and(|(name, _)| {
                    !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_')
                })
            })
            .count();
        words.drain(..variables);
        let name = words.first()?.rsplit(['/', '\\']).next()?;
        let options = |words: &[String], mark: char| {
            words[1..]
                .iter()
                .take_while(|w| w.starts_with(mark))
                .count()
        };
        // Each of these only starts what follows it.
        let skip = match name.strip_suffix(".exe").unwrap_or(name) {
            "cmd" if words.get(1).is_some_and(|word| word == "/c") => 2,
            "sh" | "bash" if words.get(1).is_some_and(|word| word == "-c") => 2,
            // The first word may be the window's title.
            "start" if words.get(1).is_some_and(String::is_empty) => 2 + options(&words[1..], '/'),
            "start" => 1 + options(&words, '/'),
            "setsid" | "nohup" => 1 + options(&words, '-'),
            "env" => 1 + options(&words, '-'),
            "explorer" | "xdg-open" | "exec" | "kde-open" | "kde-open5" | "kde-open6" => 1,
            "gio" if words.get(1).is_some_and(|word| word == "open") => 2,
            "flatpak" if words.get(1).is_some_and(|word| word == "run") => {
                let app = 2 + options(&words[1..], '-');
                (words.get(app)? == "com.valvesoftware.steam").then_some(())?;
                return Some(words.split_off(app + 1));
            }
            _ => break,
        };
        words.drain(..skip);
        // A shell takes the whole command as one word too.
        if let [one] = &words[..]
            && one.contains(' ')
            && !one.ends_with("steam.exe")
        {
            words = self::words(one);
        }
    }
    if words[0].starts_with("steam://") {
        return Some(words);
    }
    let steam = |word: &String| {
        matches!(
            word.rsplit(['/', '\\']).next(),
            Some("steam" | "steam.exe" | "steam.sh")
        )
    };
    let program = words.iter().position(steam)?;
    // Windows also finds a program whose path has spaces and no quotes: C:\Program Files\...
    let one_path = words[0].contains([':', '%'])
        && words[..program].iter().all(|word| !word.contains('.'))
        && words[program].contains('\\')
        && !words[program].contains([':', '%']);
    if program > 0 && !one_path {
        return None;
    }
    Some(words.split_off(program + 1))
}

/// Splits at spaces outside of quotes. Quotes go, and an empty pair is a word.
fn words(command: &str) -> Vec<String> {
    let (mut words, mut word, mut quote) = (vec![], None::<String>, None);
    for c in command.chars() {
        match c {
            _ if quote == Some(c) => quote = None,
            '"' | '\'' if quote.is_none() => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            _ if c.is_whitespace() && quote.is_none() => words.extend(word.take()),
            _ => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    words
        .into_iter()
        .map(|word| match word.strip_suffix('/') {
            Some(link) if link.starts_with("steam://") => link.to_owned(),
            _ => word,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn big_picture_is_opened_in_many_ways() {
        for command in [
            "steam://open/bigpicture",
            r#""steam://open/bigpicture/""#,
            "Steam://Open/BigPicture",
            r#"cmd /c start "" steam://open/bigpicture"#,
            r#"C:\Windows\System32\cmd.exe /C "start steam://open/bigpicture""#,
            r#"start "" /max "C:\Program Files (x86)\Steam\steam.exe" -bigpicture"#,
            r"C:\Program Files (x86)\Steam\steam.exe -silent -gamepadui",
            r#""%ProgramFiles(x86)%\Steam\steam.exe" steam://open/bigpicture"#,
            "explorer.exe steam://open/bigpicture",
            "setsid steam steam://open/bigpicture",
            "setsid -f /usr/bin/steam -gamepadui",
            "sh -c 'steam steam://open/bigpicture'",
            "xdg-open steam://open/bigpicture",
            "flatpak run --branch=stable com.valvesoftware.Steam -gamepadui",
        ] {
            assert!(opens(command), "{command}");
            assert!(!closes(command), "{command}");
        }
    }

    #[test]
    fn a_command_that_does_anything_else_is_none_of_them() {
        for command in [
            "",
            "start",
            "cmd /c",
            r#"cmd /c start "" steam://open/bigpicture && start "" tool.exe"#,
            "steam -gamepadui & tool",
            "steam://open/bigpicture; tool",
            // Another launcher with the same option.
            r"C:\Tools\launcher.exe -bigpicture",
            r"C:\Tools\tool.exe steam.exe -bigpicture",
            r"C:\Tools\tool C:\Steam\steam.exe -bigpicture",
            "retroarch -gamepadui",
            "tool.exe steam://open/bigpicture",
            r"C:\Steam\steam.exe -bigpicture -applaunch 570",
            "steam -gamepadui steam://rungameid/570",
            "steam://open/bigpicture tool.exe",
            "steam",
            "steam://open/games",
            "flatpak run org.example.Tool -gamepadui",
        ] {
            assert!(!opens(command), "{command}");
        }
        assert!(!closes(
            r#"steam://close/bigpicture && taskkill /im steam.exe"#
        ));
        assert!(!closes("steam steam://close/bigpicture -shutdown"));
        assert!(!closes("steam -gamepadui steam://close/bigpicture"));
        assert!(!closes("steam $(tool) steam://close/bigpicture"));
    }

    #[test]
    fn only_the_closing_of_big_picture_is_taken_out_of_a_command() {
        for (command, rest) in [
            ("steam://close/bigpicture", ":"),
            ("steam steam://close/bigpicture &", ": &"),
            (
                "setsid -f steam steam://close/bigpicture >/dev/null 2>&1 < /dev/null",
                ":",
            ),
            (
                "steam steam://close/bigpicture &> /tmp/log; tool",
                ":; tool",
            ),
            (
                "a && steam -silent steam://close/bigpicture || b",
                "a && : || b",
            ),
            (
                "pgrep -x steam&&steam steam://close/bigpicture",
                "pgrep -x steam&&:",
            ),
            (
                "echo 'a;b' | tee c\nxdg-open 'steam://close/bigpicture'",
                "echo 'a;b' | tee c\n:",
            ),
            (
                "sh -c 'sleep 1; steam steam://close/bigpicture'",
                "sh -c 'sleep 1; :'",
            ),
            (
                r#"/bin/bash -c "steam steam://close/bigpicture && x""#,
                r#"/bin/bash -c ": && x""#,
            ),
        ] {
            assert_eq!(without_close(command).as_deref(), Some(rest), "{command}");
        }
        for command in [
            "",
            "exit 0",
            "steam steam://open/bigpicture",
            "echo steam://close/bigpicture",
            "echo 'x; steam steam://close/bigpicture'",
            "steam steam://close/bigpicture > log -shutdown",
            "steam steam://close/bigpicture -shutdown",
            "é; steam steam://rungameid/570 &",
        ] {
            assert_eq!(without_close(command), None, "{command}");
        }
    }

    #[test]
    fn big_picture_is_closed_in_many_ways() {
        for command in [
            " steam://close/bigpicture ",
            "STEAM://close/BigPicture",
            r#"cmd /c start "" "steam://close/bigpicture""#,
            r#""C:\Program Files (x86)\Steam\steam.exe" steam://close/bigpicture"#,
            "setsid steam steam://close/bigpicture",
            "steam -silent steam://close/bigpicture",
            "DISPLAY=:0 steam steam://close/bigpicture",
            "exec env -i LANG=C /usr/games/steam steam://close/bigpicture",
            r#""$HOME/.local/share/Steam/steam.sh" steam://close/bigpicture"#,
            "gio open steam://close/bigpicture",
            "flatpak run com.valvesoftware.Steam steam://close/bigpicture",
        ] {
            assert!(closes(command), "{command}");
            assert!(!opens(command), "{command}");
        }
    }
}
