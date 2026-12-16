//! Raw OSC observer for notifications that alacritty_terminal does not surface.

use alacritty_terminal::vte::{Parser, Perform};

/// Observes OSC 9 and OSC 777;notify sequences in the byte stream.
///
/// This runs a second lightweight VTE parser alongside alacritty_terminal's
/// processor. It only implements `osc_dispatch`; all other actions are no-ops.
#[derive(Default)]
pub(crate) struct NoticeScanner {
    parser: Parser,
}

impl NoticeScanner {
    /// Scan `bytes`, returning any notifications completed by this chunk.
    pub(crate) fn scan(&mut self, bytes: &[u8]) -> Vec<(Option<String>, String)> {
        struct Collector {
            notices: Vec<(Option<String>, String)>,
        }

        impl Perform for Collector {
            fn osc_dispatch(&mut self, params: &[&[u8]], _bell_terminated: bool) {
                if let Some(notice) = parse_notification(params) {
                    self.notices.push(notice);
                }
            }
        }

        let mut collector = Collector {
            notices: Vec::new(),
        };
        self.parser.advance(&mut collector, bytes);
        collector.notices
    }
}

fn join_params(params: &[&[u8]]) -> String {
    params
        .iter()
        .map(|param| String::from_utf8_lossy(param))
        .collect::<Vec<_>>()
        .join(";")
}

fn parse_notification(params: &[&[u8]]) -> Option<(Option<String>, String)> {
    let kind = *params.first()?;
    let notice = match kind {
        b"9" => {
            // ConEmu overloads OSC 9 with numeric commands (progress bars, cwd);
            // a leading all-digit parameter is not a notification.
            if params.len() > 1 && !params[1].is_empty() && params[1].iter().all(u8::is_ascii_digit)
            {
                return None;
            }
            if params.len() < 2 {
                return None;
            }
            let body = join_params(&params[1..]);
            (None, body)
        }
        b"777" => {
            if params.get(1).copied() != Some(b"notify".as_slice()) {
                return None;
            }
            let title = params
                .get(2)
                .map(|param| String::from_utf8_lossy(param).into_owned());
            let body = if params.len() > 3 {
                join_params(&params[3..])
            } else {
                String::new()
            };
            (title, body)
        }
        _ => return None,
    };
    if notice.1.trim().is_empty() {
        return None;
    }
    Some(notice)
}
