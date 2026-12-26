//! Chat-completions servers sometimes send a leading <think> block as
//! ordinary, visible content. Only recognize the envelope at the start of
//! the reply. Examples inside prose, code and tool arguments are literal.
#[derive(Default)]
pub(super) struct Tagged {
    pending: String,
    phase: Phase,
}

#[derive(Default)]
enum Phase {
    #[default]
    Start,
    Body(&'static str),
    Answer,
}

impl Tagged {
    pub(super) fn split(&mut self, chunk: String, end: bool) -> (String, String) {
        if matches!(self.phase, Phase::Answer) {
            return (String::new(), chunk);
        }
        let mut text = if self.pending.is_empty() {
            chunk
        } else {
            self.pending.push_str(&chunk);
            std::mem::take(&mut self.pending)
        };
        if matches!(self.phase, Phase::Start) {
            let leading = text.trim_start();
            for (open, close) in [("<think>", "</think>"), ("<thinking>", "</thinking>")] {
                if let Some(body) = leading.strip_prefix(open) {
                    self.phase = Phase::Body(close);
                    text.drain(..text.len() - body.len());
                    break;
                }
                if !end && text.len() < 64 && open.starts_with(leading) {
                    self.pending = text;
                    return Default::default();
                }
            }
        }
        if let Phase::Body(close) = self.phase {
            if let Some(i) = text.find(close) {
                self.phase = Phase::Answer;
                let answer = text.split_off(i + close.len());
                text.truncate(i);
                return (text, answer);
            }
            if !end {
                // Retain at most one incomplete ASCII delimiter across SSE frames.
                for n in (1..close.len()).rev() {
                    if text.ends_with(&close[..n]) {
                        self.pending = text.split_off(text.len() - n);
                        break;
                    }
                }
            }
            return (text, String::new());
        }
        self.phase = Phase::Answer;
        (String::new(), text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn parts(input: &str) -> (String, String) {
        let mut parser = Tagged::default();
        let mut out = (String::new(), String::new());
        for c in input.chars().map(Some).chain([None]) {
            let (first, second) =
                parser.split(c.map(|s| s.to_string()).unwrap_or_default(), c.is_none());
            out.0.push_str(&first);
            out.1.push_str(&second);
        }
        out
    }

    #[test]
    fn tags_can_split_at_every_delimiter_and_unicode_character() {
        for name in ["think", "thinking"] {
            let reply = format!("\n<{name}>Sample 範囲 < 2\n</{name}>result 🎨");
            let expected = ("Sample 範囲 < 2\n".to_owned(), "result 🎨".to_owned());
            assert_eq!(parts(&reply), expected);
            assert_eq!(Tagged::default().split(reply, true), expected);
        }
    }

    #[test]
    fn ordinary_replies_are_literal_and_partial_blocks_do_not_become_answers() {
        for text in [
            "",
            " <th",
            "\n<thing>",
            "Example <think>demo</think>",
            "`<think>`",
            "\n\nHello",
        ] {
            assert_eq!(parts(text), (String::new(), text.into()));
        }
        assert_eq!(
            parts("<think>sample</th"),
            ("sample</th".into(), String::new())
        );
    }
}
