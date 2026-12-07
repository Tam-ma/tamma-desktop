//! `tamma-shell-reader serve`: the `tamma-shell-reader/1` stdio server.
//!
//! Writes the ready line, then answers each request line on stdin with one line on stdout, in
//! order, flushing after each. Exits 0 at the end of stdin. Diagnostics go to stderr only, and
//! never carry a request's text.
#![forbid(unsafe_code)]

use std::io::{self, BufRead, Write};
use std::process::ExitCode;

const USAGE: &str = "usage: tamma-shell-reader serve\n\
    Answers tamma-shell-reader/1 requests: one JSON object per line on stdin, one per line on stdout.";

fn main() -> ExitCode {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["serve"] => match serve() {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("tamma-shell-reader: stdio failed: {}", e.kind());
                ExitCode::FAILURE
            }
        },
        ["--version" | "-V"] => {
            println!("tamma-shell-reader {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}

fn serve() -> io::Result<()> {
    // A panic's message may quote the request it was answering: only the fact reaches stderr.
    std::panic::set_hook(Box::new(|_| {
        eprintln!("tamma-shell-reader: a request failed; it is answered fail-closed");
    }));
    tamma_shell_reader::prepare();
    let stdout = io::stdout();
    let mut out = stdout.lock();
    writeln!(out, "{}", tamma_shell_reader::ready_line())?;
    out.flush()?;
    eprintln!("tamma-shell-reader {}: ready", env!("CARGO_PKG_VERSION"));
    let stdin = io::stdin();
    let mut input = stdin.lock();
    let mut line = Vec::new();
    loop {
        let answer = match next_line(&mut input, &mut line)? {
            Line::End => return Ok(()),
            Line::TooLarge => tamma_shell_reader::oversize_answer(),
            Line::Read => tamma_shell_reader::answer(&line),
        };
        writeln!(out, "{answer}")?;
        out.flush()?;
    }
}

enum Line {
    /// The request is in the buffer.
    Read,
    /// The line passed the size limit; it was read through and dropped.
    TooLarge,
    /// The end of stdin.
    End,
}

/// Reads the next line into `buf` (without its newline), holding at most
/// [`tamma_shell_reader::MAX_LINE_BYTES`]: past that, the rest of the line is read and dropped.
fn next_line(input: &mut impl BufRead, buf: &mut Vec<u8>) -> io::Result<Line> {
    buf.clear();
    let mut over = false;
    let mut any = false;
    loop {
        let available = match input.fill_buf() {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if available.is_empty() {
            return Ok(match (any, over) {
                (false, _) => Line::End,
                (true, true) => Line::TooLarge,
                (true, false) => Line::Read,
            });
        }
        any = true;
        let (chunk, ends) = match available.iter().position(|b| *b == b'\n') {
            Some(i) => (&available[..i], Some(i + 1)),
            None => (available, None),
        };
        if !over {
            if buf.len() + chunk.len() > tamma_shell_reader::MAX_LINE_BYTES {
                over = true;
                buf.clear();
                buf.shrink_to_fit();
            } else {
                buf.extend_from_slice(chunk);
            }
        }
        let used = ends.unwrap_or(available.len());
        input.consume(used);
        if ends.is_some() {
            return Ok(if over { Line::TooLarge } else { Line::Read });
        }
    }
}
