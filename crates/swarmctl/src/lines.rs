//! A session's output as lines of text, each as it ended up on the screen: a
//! shell redrawing its prompt, a progress bar going back with `\r` or
//! backspace editing write over what was there. `swarmctl dump` prints them as
//! text, `dump --html` with their colors.
//!
//! Only the line being written is kept as cells, so output of any size goes
//! through in one pass. Moves to another line can't change lines already
//! written: what follows one starts a new line.

use std::fmt::Write as _;

use unicode_width::UnicodeWidthChar;

/// A blank left by an erase or a cursor move, or a space written over
/// something. Those at the end of a line are left out.
const BLANK: u32 = u32::MAX;
/// The rest of a wide character or a tab.
const CONT: u32 = u32::MAX - 1;
/// The last column, left empty by a wide character that didn't fit.
const GAP: u32 = u32::MAX - 2;
/// Cells from here on are characters with combining marks: an index into `clusters`.
const CLUSTER: u32 = 0x11_0000;

/// Cells of one line kept before its first rows are written out.
const MAX_CELLS: usize = 1 << 16;
/// No terminal is wider.
const MAX_WIDTH: usize = 4096;

type Rgb = [u8; 3];

#[derive(Default, Clone, Copy, PartialEq)]
struct Style {
    fg: Option<Rgb>,
    bg: Option<Rgb>,
    bold: bool,
    italic: bool,
    underline: bool,
    inverse: bool,
}

impl Style {
    fn css(&self) -> String {
        let (fg, bg) = if self.inverse {
            (Some(self.bg.unwrap_or([0x1b, 0x1b, 0x1d])), Some(self.fg.unwrap_or([0xe6; 3])))
        } else {
            (self.fg, self.bg)
        };
        let mut css = String::new();
        if let Some([r, g, b]) = fg {
            let _ = write!(css, "color:#{r:02x}{g:02x}{b:02x};");
        }
        if let Some([r, g, b]) = bg {
            let _ = write!(css, "background:#{r:02x}{g:02x}{b:02x};");
        }
        if self.bold {
            css.push_str("font-weight:bold;");
        }
        if self.italic {
            css.push_str("font-style:italic;");
        }
        if self.underline {
            css.push_str("text-decoration:underline;");
        }
        css
    }

    /// Whether a space in this style can be seen.
    fn shows_spaces(&self) -> bool {
        self.bg.is_some() || self.underline || self.inverse
    }
}

#[derive(Clone, Copy)]
struct Cell {
    /// A character, or one of the constants above.
    ch: u32,
    style: Style,
}

const ERASED: Cell =
    Cell { ch: BLANK, style: Style { fg: None, bg: None, bold: false, italic: false, underline: false, inverse: false } };

#[derive(Default, Clone, Copy, PartialEq)]
enum State {
    #[default]
    Text,
    /// After ESC, and the intermediate bytes of a sequence such as `ESC ( B`.
    Escape,
    EscapeMore,
    /// In a CSI sequence (`ESC [`), until its final byte.
    Csi,
    /// In a string (OSC, DCS, APC, PM, SOS) until BEL or `ESC \`.
    Str,
    /// ESC seen inside a string.
    StrEscape,
}

/// Feed it output in pieces of any size; [`Lines::take`] gives the finished lines.
pub struct Lines {
    html: bool,
    /// Columns of the terminal: text past them wraps, and `\r` goes back to
    /// the start of the wrapped row, not of the whole line.
    width: usize,
    state: State,
    params: String,
    /// The start of a UTF-8 character cut off at the end of the last piece.
    carry: Vec<u8>,
    style: Style,
    /// The line being written, all its wrapped rows one after another.
    cells: Vec<Cell>,
    clusters: Vec<String>,
    /// The first cell of the cursor's row: a multiple of `width`.
    base: usize,
    /// The cursor: `base + width` once the row is full, until the next character wraps.
    pos: usize,
    /// The start of this line is in `out` already.
    partial: bool,
    /// Counts lines, so a saved cursor is known to be in an earlier one.
    line: u64,
    saved: Option<(u64, usize, usize)>,
    /// The screen row a program last moved to, while the cursor is still on it.
    row: Option<usize>,
    out: String,
}

impl Lines {
    pub fn text(cols: u16) -> Lines {
        Lines::new(cols, false)
    }

    /// Lines as HTML: escaped, in `span`s with their colors, bold, italic and underline.
    pub fn html(cols: u16) -> Lines {
        Lines::new(cols, true)
    }

    fn new(cols: u16, html: bool) -> Lines {
        Lines {
            html,
            width: if cols < 2 { 80 } else { (cols as usize).min(MAX_WIDTH) },
            state: State::Text,
            params: String::new(),
            carry: Vec::new(),
            style: Style::default(),
            cells: Vec::new(),
            clusters: Vec::new(),
            base: 0,
            pos: 0,
            partial: false,
            line: 0,
            saved: None,
            row: None,
            out: String::new(),
        }
    }

    /// The lines finished since the last call.
    pub fn take(&mut self) -> String {
        std::mem::take(&mut self.out)
    }

    /// What's left, with the last line, which no newline ended.
    pub fn finish(mut self) -> String {
        if !std::mem::take(&mut self.carry).is_empty() {
            self.invalid();
        }
        self.write_cells(self.cells.len(), true);
        self.out
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        let joined;
        let mut rest = bytes;
        if !self.carry.is_empty() {
            joined = [&std::mem::take(&mut self.carry), bytes].concat();
            rest = &joined;
        }
        while let Some(&b) = rest.first() {
            if self.state == State::Text && b >= 0x20 && b != 0x7f {
                let end = rest.iter().position(|&b| b < 0x20 || b == 0x7f).unwrap_or(rest.len());
                let (run, tail) = rest.split_at(end);
                self.print_run(run, tail.is_empty());
                rest = tail;
            } else {
                self.state = self.control(b);
                rest = &rest[1..];
            }
        }
    }

    /// Text without control bytes. `last`: more of a character cut off at its end may come.
    fn print_run(&mut self, mut run: &[u8], last: bool) {
        loop {
            let (good, bad) = match std::str::from_utf8(run) {
                Ok(text) => (text, None),
                Err(e) => {
                    let (good, bad) = run.split_at(e.valid_up_to());
                    (std::str::from_utf8(good).unwrap_or_default(), Some((bad, e.error_len())))
                }
            };
            let mut text = good;
            while let Some(c) = text.chars().next() {
                let n = self.append(text.as_bytes());
                if n == 0 {
                    self.print(c);
                }
                text = &text[n.max(c.len_utf8())..];
            }
            match bad {
                None => return,
                Some((bad, None)) if last => {
                    self.carry = bad.to_vec();
                    return;
                }
                Some((bad, len)) => {
                    self.invalid();
                    run = &bad[len.unwrap_or(bad.len())..];
                }
            }
        }
    }

    /// The usual case, done at once: ASCII at the end of the line, as much as
    /// fits in the row. Gives how many bytes that was.
    fn append(&mut self, text: &[u8]) -> usize {
        if self.pos != self.cells.len() {
            return 0;
        }
        let room = text.len().min(self.base + self.width - self.pos);
        let n = text[..room].iter().position(|b| !b.is_ascii()).unwrap_or(room);
        let style = self.style;
        self.cells.extend(text[..n].iter().map(|&b| Cell { ch: b as u32, style }));
        self.pos += n;
        n
    }

    /// Bytes that aren't UTF-8, an 8-bit control such as 0x9b among them: a
    /// page shows there was something, text leaves them out.
    fn invalid(&mut self) {
        if self.html {
            self.print(char::REPLACEMENT_CHARACTER);
        }
    }

    fn control(&mut self, b: u8) -> State {
        use State::*;
        match (self.state, b) {
            (Text, 0x1b) => return Escape,
            (Text, b'\n') => self.newline(),
            (Text, b'\r') => self.carriage_return(),
            (Text, b'\t') => self.tab(),
            (Text, 0x08) => self.set_column(self.column().saturating_sub(1)),
            (Text, _) => {}
            (Escape | EscapeMore, 0x1b) => return Escape,
            (Escape, b'[') => {
                self.params.clear();
                return Csi;
            }
            (Escape, b']' | b'P' | b'_' | b'^' | b'X') => return Str,
            (Escape | EscapeMore, 0x20..=0x2f) => return EscapeMore,
            (Escape, b'7') => self.save(),
            (Escape, b'8') => self.restore(),
            (Escape, b'D') => self.down(1),
            (Escape, b'E') => {
                self.down(1);
                self.set_column(0);
            }
            (Escape, b'M') => self.up(1),
            (Escape | EscapeMore, _) => {}
            (Csi, 0x1b) => return Escape,
            (Csi, 0x40..=0x7e) => {
                let params = std::mem::take(&mut self.params);
                self.csi(&params, b);
                self.params = params;
            }
            (Csi, b) => {
                if self.params.len() < 256 {
                    self.params.push(b as char);
                }
                return Csi;
            }
            (Str, 0x07) | (StrEscape, b'\\') => {}
            (Str | StrEscape, 0x1b) => return StrEscape,
            (Str | StrEscape, _) => return Str,
        }
        Text
    }

    fn csi(&mut self, params: &str, action: u8) {
        if let Some(modes) = params.strip_prefix('?') {
            // Programs that take the whole screen switch to another one and back.
            if matches!(action, b'h' | b'l') && modes.split(';').any(|m| matches!(m, "47" | "1047" | "1049")) {
                self.leave_line(0);
            }
            return;
        }
        // Private or with intermediate bytes: another sequence than the final byte says.
        if !params.bytes().all(|b| b.is_ascii_digit() || b == b';' || b == b':') {
            return;
        }
        let param = |i: usize| params.split(';').nth(i).and_then(|p| p.parse::<usize>().ok()).unwrap_or(0);
        let n = param(0).clamp(1, MAX_WIDTH);
        let row_end = self.base + self.width;
        match action {
            b'm' => self.sgr(params),
            b'A' => self.up(n),
            b'B' | b'e' => self.down(n),
            b'C' | b'a' => self.set_column(self.column() + n),
            b'D' => self.set_column(self.column().saturating_sub(n)),
            b'E' => {
                self.down(n);
                self.set_column(0);
            }
            b'F' => {
                self.up(n);
                self.set_column(0);
            }
            b'G' | b'`' => self.set_column(n - 1),
            b'H' | b'f' => {
                self.set_row(param(0).max(1));
                self.set_column(param(1).max(1) - 1);
            }
            b'd' => self.set_row(param(0).max(1)),
            b'J' if param(0) == 0 => self.erase(self.pos, self.cells.len()),
            b'K' => match param(0) {
                0 => self.erase(self.pos, row_end),
                1 => self.erase(self.base, (self.pos + 1).min(row_end)),
                2 => self.erase(self.base, row_end),
                _ => {}
            },
            b'X' => self.erase(self.pos, (self.pos + n).min(row_end)),
            b'P' => self.delete(n),
            b'@' => self.insert(n),
            b's' if params.is_empty() => self.save(),
            b'u' if params.is_empty() => self.restore(),
            _ => {}
        }
    }

    /// The cursor's column; the last one while a full row waits to wrap.
    fn column(&self) -> usize {
        (self.pos - self.base).min(self.width - 1)
    }

    fn set_column(&mut self, col: usize) {
        self.pos = self.base + col.min(self.width - 1);
    }

    fn print(&mut self, c: char) {
        let width = if c.is_ascii() {
            1
        } else if swarm_proto::is_unsafe_char(c) {
            return;
        } else {
            c.width().unwrap_or(0)
        };
        if width == 0 {
            return self.combine(c);
        }
        if self.pos + width > self.base + self.width {
            self.wrap();
        }
        if c == ' ' && self.pos < self.cells.len() && !self.style.shows_spaces() {
            self.put(BLANK, 1);
        } else {
            self.put(c as u32, width);
        }
    }

    /// On to the next row of the same line.
    fn wrap(&mut self) {
        let end = self.base + self.width;
        if self.pos < end {
            self.erase(self.pos, end);
            self.pad(self.pos);
            self.cells.resize(end.max(self.cells.len()), Cell { ch: GAP, ..ERASED });
        }
        self.base = end;
        self.pos = end;
        self.row = None;
        if self.base >= MAX_CELLS {
            self.write_cells(self.base, false);
            self.partial = true;
            self.line += 1;
            self.base = 0;
            self.pos = 0;
        }
    }

    /// Writes a character over `width` cells at the cursor, which fit in the row.
    fn put(&mut self, ch: u32, width: usize) {
        let cell = Cell { ch, style: self.style };
        let cont = Cell { ch: CONT, style: self.style };
        let end = self.pos + width;
        self.pad(self.pos);
        if self.pos < self.cells.len() {
            self.split_at(self.pos);
            self.split_at(end);
            if self.cells.len() < end {
                self.cells.resize(end, cont);
            }
            self.cells[self.pos] = cell;
            self.cells[self.pos + 1..end].fill(cont);
        } else {
            self.cells.push(cell);
            for _ in 1..width {
                self.cells.push(cont);
            }
        }
        self.pos = end;
    }

    /// Blanks up to cell `to`, where the cursor moved past what's written.
    fn pad(&mut self, to: usize) {
        if self.cells.len() < to {
            self.cells.resize(to, ERASED);
        }
    }

    /// Before cells from `at` on change but not those before, or the other way
    /// around: a wide character or tab across the two is gone from both.
    fn split_at(&mut self, at: usize) {
        if !matches!(self.cells.get(at), Some(c) if c.ch == CONT) {
            return;
        }
        let from = self.cells[..at].iter().rposition(|c| c.ch != CONT).unwrap_or(0);
        let to = self.cells[at..].iter().position(|c| c.ch != CONT).map_or(self.cells.len(), |n| at + n);
        self.cells[from..to].fill(ERASED);
    }

    /// A combining mark (an accent, an emoji's variation) joins the character before it.
    fn combine(&mut self, c: char) {
        let before = self.pos.min(self.cells.len());
        let Some(at) = self.cells[self.base.min(before)..before].iter().rposition(|c| c.ch != CONT) else { return };
        let cell = &mut self.cells[self.base + at];
        match cell.ch {
            BLANK | GAP => {}
            ch => match char::from_u32(ch) {
                Some(first) => {
                    cell.ch = CLUSTER + self.clusters.len() as u32;
                    self.clusters.push(String::from_iter([first, c]));
                }
                None => self.clusters[(ch - CLUSTER) as usize].push(c),
            },
        }
    }

    /// A tab past the text is kept as one; over text it only moves the cursor.
    fn tab(&mut self) {
        if self.pos < self.cells.len() && self.pos < self.base + self.width {
            return self.set_column((self.column() / 8 + 1) * 8);
        }
        if self.pos == self.base + self.width {
            self.wrap();
        }
        let col = self.pos - self.base;
        self.put('\t' as u32, ((col / 8 + 1) * 8).min(self.width) - col);
    }

    fn carriage_return(&mut self) {
        if !self.end_of_line_mark() {
            self.pos = self.base;
        }
    }

    /// Shells make sure a prompt starts on a row of its own with a mark (zsh a
    /// reversed `%`, or `#` for root; fish `⏎`), one column less than the
    /// terminal's of spaces, and `\r`: after output that didn't end its line
    /// that wraps to the next row, else the prompt writes over the mark. The
    /// spaces also tell the width the terminal had then.
    fn end_of_line_mark(&mut self) -> bool {
        let before = &self.cells[..self.pos.min(self.cells.len())];
        let spaces = before.iter().rev().take(MAX_WIDTH).take_while(|c| c.ch == ' ' as u32 || c.ch == BLANK).count();
        let Some(at) = before.len().checked_sub(spaces + 1).filter(|_| spaces >= 19) else { return false };
        let mark = before[at];
        let is_mark = match char::from_u32(mark.ch) {
            Some('%' | '#') => mark.style.inverse && mark.style.bold,
            Some('⏎') => true,
            _ => false,
        };
        if !is_mark {
            return false;
        }
        self.width = (spaces + 1).min(MAX_WIDTH);
        // In the first column it's on the prompt's own row.
        self.cells.truncate(if at % self.width == 0 { at } else { at + 1 });
        self.leave_line(0);
        true
    }

    fn newline(&mut self) {
        if self.base + self.width < self.cells.len() {
            // Above the last row of a wrapped line.
            return self.down(1);
        }
        self.end_line();
        self.pos = 0;
    }

    fn up(&mut self, n: usize) {
        self.row = None;
        match self.base.checked_sub(n * self.width) {
            Some(base) => {
                self.pos -= self.base - base;
                self.base = base;
            }
            None => self.leave_line(self.column()),
        }
    }

    fn down(&mut self, n: usize) {
        self.row = None;
        let by = n * self.width;
        if self.base + by < self.cells.len() {
            self.base += by;
            self.pos += by;
        } else {
            self.leave_line(self.column());
        }
    }

    fn set_row(&mut self, row: usize) {
        if self.row != Some(row) {
            self.leave_line(self.column());
            self.row = Some(row);
        }
    }

    fn save(&mut self) {
        self.saved = Some((self.line, self.base, self.pos));
    }

    fn restore(&mut self) {
        match self.saved {
            Some((line, base, pos)) if line == self.line => (self.base, self.pos) = (base, pos),
            Some((_, base, pos)) => self.leave_line(pos - base),
            None => {}
        }
    }

    /// The cursor goes to another line, which can't be changed anymore: what
    /// comes next is a line of its own.
    fn leave_line(&mut self, col: usize) {
        if !self.cells.is_empty() || self.partial {
            self.end_line();
        }
        self.base = 0;
        self.row = None;
        self.set_column(col);
    }

    fn end_line(&mut self) {
        self.write_cells(self.cells.len(), true);
        self.out.push('\n');
        self.partial = false;
        self.clusters.clear();
        self.line += 1;
        self.base = 0;
        self.row = None;
    }

    /// Blanks for the cells `from..to`; none are kept at the end of the line.
    fn erase(&mut self, from: usize, to: usize) {
        if from >= to || from >= self.cells.len() {
            return;
        }
        self.split_at(from);
        if to >= self.cells.len() {
            self.cells.truncate(from);
        } else {
            self.split_at(to);
            self.cells[from..to].fill(ERASED);
        }
    }

    /// Takes out `n` characters at the cursor; the rest of the row moves left.
    fn delete(&mut self, n: usize) {
        let end = self.cells.len().min(self.base + self.width);
        if self.pos >= end {
            return;
        }
        let n = n.min(end - self.pos);
        self.split_at(self.pos);
        self.split_at(self.pos + n);
        self.cells[self.pos..end].rotate_left(n);
        self.cells[end - n..end].fill(ERASED);
    }

    /// Puts `n` blanks at the cursor; the rest of the row moves right, and what passes its end is lost.
    fn insert(&mut self, n: usize) {
        let row_end = self.base + self.width;
        if self.pos >= self.cells.len().min(row_end) {
            return;
        }
        let n = n.min(row_end - self.pos);
        self.pad((self.cells.len() + n).min(row_end));
        let end = self.cells.len().min(row_end);
        self.split_at(self.pos);
        self.split_at(end - n);
        self.cells[self.pos..end].rotate_right(n);
        self.cells[self.pos..self.pos + n].fill(ERASED);
    }

    /// Moves the first `n` cells to `out`; `end`: they're the end of the line.
    fn write_cells(&mut self, n: usize, end: bool) {
        let blanks = if end { self.cells[..n].iter().rev().take_while(|c| c.ch == BLANK).count() } else { 0 };
        let mut style = Style::default();
        for cell in &self.cells[..n - blanks] {
            if self.html && cell.style != style {
                if style != Style::default() {
                    self.out.push_str("</span>");
                }
                style = cell.style;
                if style != Style::default() {
                    let _ = write!(self.out, "<span style=\"{}\">", style.css());
                }
            }
            let c = match cell.ch {
                CONT | GAP => continue,
                BLANK => ' ',
                ch => match char::from_u32(ch) {
                    Some(c) => c,
                    None => {
                        let text = &self.clusters[(ch - CLUSTER) as usize];
                        if self.html {
                            escape_into(&mut self.out, text);
                        } else {
                            self.out.push_str(text);
                        }
                        continue;
                    }
                },
            };
            if self.html {
                escape_char(&mut self.out, c);
            } else {
                self.out.push(c);
            }
        }
        if style != Style::default() {
            self.out.push_str("</span>");
        }
        self.cells.drain(..n);
    }

    fn sgr(&mut self, params: &str) {
        let codes: Vec<u16> = params.split([';', ':']).map(|p| p.parse().unwrap_or(0)).collect();
        let mut i = 0;
        while i < codes.len() {
            let s = &mut self.style;
            match codes[i] {
                0 => *s = Style::default(),
                1 => s.bold = true,
                3 => s.italic = true,
                4 => s.underline = true,
                7 => s.inverse = true,
                22 => s.bold = false,
                23 => s.italic = false,
                24 => s.underline = false,
                27 => s.inverse = false,
                c @ 30..=37 => s.fg = Some(palette(c - 30)),
                39 => s.fg = None,
                c @ 40..=47 => s.bg = Some(palette(c - 40)),
                49 => s.bg = None,
                c @ 90..=97 => s.fg = Some(palette(c - 90 + 8)),
                c @ 100..=107 => s.bg = Some(palette(c - 100 + 8)),
                c @ (38 | 48) => {
                    let color = match codes.get(i + 1) {
                        Some(5) => {
                            let n = codes.get(i + 2).copied().unwrap_or(0);
                            i += 2;
                            Some(palette(n.min(255)))
                        }
                        Some(2) => {
                            let at = |k: usize| codes.get(i + k).copied().unwrap_or(0).min(255) as u8;
                            let rgb = [at(2), at(3), at(4)];
                            i += 4;
                            Some(rgb)
                        }
                        _ => None,
                    };
                    if c == 38 {
                        s.fg = color;
                    } else {
                        s.bg = color;
                    }
                }
                _ => {}
            }
            i += 1;
        }
    }
}

/// xterm's 256 colors.
fn palette(n: u16) -> Rgb {
    const BASE: [u32; 16] = [
        0x000000, 0xcd3131, 0x0dbc79, 0xe5e510, 0x2472c8, 0xbc3fbc, 0x11a8cd, 0xe5e5e5, 0x666666, 0xf14c4c, 0x23d18b,
        0xf5f543, 0x3b8eea, 0xd670d6, 0x29b8db, 0xffffff,
    ];
    match n {
        0..=15 => {
            let [_, r, g, b] = BASE[n as usize].to_be_bytes();
            [r, g, b]
        }
        16..=231 => {
            let n = n - 16;
            let level = |v: u16| if v == 0 { 0 } else { 55 + v as u8 * 40 };
            [level(n / 36), level((n / 6) % 6), level(n % 6)]
        }
        _ => [8 + (n - 232) as u8 * 10; 3],
    }
}

fn escape_char(out: &mut String, c: char) {
    match c {
        '&' => out.push_str("&amp;"),
        '<' => out.push_str("&lt;"),
        '>' => out.push_str("&gt;"),
        '"' => out.push_str("&quot;"),
        c => out.push(c),
    }
}

fn escape_into(out: &mut String, text: &str) {
    text.chars().for_each(|c| escape_char(out, c));
}

pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    escape_into(&mut out, text);
    out
}

#[cfg(test)]
mod tests {
    use super::Lines;

    fn render(mut lines: Lines, output: &[u8], piece: usize) -> String {
        let mut out = String::new();
        for p in output.chunks(piece) {
            lines.feed(p);
            out.push_str(&lines.take());
        }
        out + &lines.finish()
    }

    /// As text on 80 columns; the same however the output is cut up.
    fn text(output: impl AsRef<[u8]>) -> String {
        let output = output.as_ref();
        let whole = render(Lines::text(80), output, output.len().max(1));
        for piece in [1, 2, 3, 7] {
            assert_eq!(render(Lines::text(80), output, piece), whole, "in pieces of {piece}");
        }
        whole
    }

    fn html(output: impl AsRef<[u8]>) -> String {
        render(Lines::html(80), output.as_ref(), 1 << 20)
    }

    /// What zsh writes before a prompt on a terminal of `cols` columns, and the prompt.
    fn zsh_prompt(cols: usize) -> String {
        let spaces = " ".repeat(cols - 1);
        format!("\x1b[1m\x1b[7m%\x1b[27m\x1b[1m\x1b[0m{spaces}\r \r\r\x1b[0m\x1b[27m\x1b[24m\x1b[Jshop % \x1b[K\x1b[?2004h")
    }

    #[test]
    fn a_redrawn_zsh_prompt_shows_once() {
        let p = zsh_prompt(80);
        let redraw = format!("{p}\r\r\x1b[0m\x1b[27m\x1b[24m\x1b[Jshop % \x1b[Ke\x08echo third\x1b[?2004l\r\r\nthird\r\n{p}");
        assert_eq!(text(&redraw), "shop % echo third\nthird\nshop % ");
        assert_eq!(html(&redraw), "shop % echo third\nthird\nshop % ");
    }

    #[test]
    fn zsh_marks_output_without_a_newline() {
        // The mark also tells the terminal was wider or narrower than it is now.
        for cols in [80, 40, 132] {
            let out = format!("{p}printf abc\r\r\nabc{p}ls\r\r\n{full}{p}", p = zsh_prompt(cols), full = "x".repeat(cols));
            assert_eq!(text(out), format!("shop % printf abc\nabc%\nshop % ls\n{}\nshop % ", "x".repeat(cols)));
        }
        let out = format!("a\x1b[2m⏎\x1b[m{}\r⏎ \r\x1b[2K> ls", " ".repeat(79));
        assert_eq!(text(out), "a⏎\n> ls");
    }

    #[test]
    fn progress_bars_show_their_last_state() {
        assert_eq!(text("get 5%\rget 50%\rget 100%\r\nok\n"), "get 100%\nok\n");
        assert_eq!(text("Building 1/3: long\r\x1b[KBuilding 2/3\r\x1b[K    Finished\r\n"), "    Finished\n");
        // Without an erase the rest stays, unless spaces go over it.
        assert_eq!(text("downloading\rdone\n"), "doneloading\n");
        assert_eq!(text("downloading\rdone       \n"), "done\n");
        assert_eq!(text("\x1b[2K\x1b[1Ga\x1b[2K\x1b[1Gb\n"), "b\n");
    }

    #[test]
    fn line_editing() {
        assert_eq!(text("$ echo hix\x08 \x08\x08ello\x08\x08\x08\x08\x08j\r\n"), "$ echo jello\n");
        assert_eq!(text("$ lss\x08\x1b[K -l\r\n"), "$ ls -l\n");
        // Backspace stops at the first column.
        assert_eq!(text("ab\x08\x08\x08\x08cd"), "cd");
        // Left, right, to a column, and a tab over text.
        assert_eq!(text("abcdef\x1b[4DC\x1b[2CF\x1b[1GA\x1b[4`D"), "AbCDeF");
        assert_eq!(text("0123456789\r\tX"), "01234567X9");
        // Insert, delete and erase characters; erase to the start.
        assert_eq!(text("git comit\x1b[2D\x1b[1@m"), "git commit");
        assert_eq!(text("git commmit\x1b[3D\x1b[P\r\n"), "git commit\n");
        assert_eq!(text("abcdef\r\x1b[2X"), "  cdef");
        assert_eq!(text("abcdef\x1b[4D\x1b[1K"), "   def");
        // Moves past the text leave blanks, but not at the end.
        assert_eq!(text("a\x1b[3Cb\x1b[9C\n\x1b[4Gx"), "a   b\n   x");
        assert_eq!(text("ab\x1b7cd\x1b8X"), "abXd");
    }

    #[test]
    fn wrapped_rows_stay_one_line() {
        let long = "x".repeat(200);
        assert_eq!(text(format!("{long}\r\n")), format!("{long}\n"));
        // Line editors go to the next row with a space and `\r`, and back up to edit.
        let typed = format!("{}{} \r{}", "$ ", "a".repeat(78), "bcd");
        assert_eq!(text(&typed), format!("$ {}bcd", "a".repeat(78)));
        assert_eq!(text(format!("{typed}\x1b[A\r# \x1b[1B\x08\x08Z\r\n")), format!("# {}Zcd\n", "a".repeat(78)));
        // A wide character that doesn't fit goes to the next row whole.
        assert_eq!(text(format!("{}日\rX", "a".repeat(79))), format!("{}X", "a".repeat(79)));
        // Tabs, however long the line.
        let row = vec!["field"; 100].join("\t");
        assert_eq!(text(format!("{row}\n")), format!("{row}\n"));
        let huge = "0123456789".repeat(30_000);
        assert_eq!(render(Lines::text(80), format!("{huge}\nend").as_bytes(), 4096), format!("{huge}\nend"));
    }

    #[test]
    fn wide_and_combined_characters() {
        assert_eq!(text("日本語\x08\x08x"), "日本x");
        // Half of a wide character written over leaves a blank for the rest.
        assert_eq!(text("日本\rx"), "x 本");
        assert_eq!(text("日本\x1b[3D\x1b[K!"), " !");
        assert_eq!(text("日本語\r\x1b[2P"), "本語");
        assert_eq!(text("cafe\u{301}s\x08z ❤\u{fe0f}"), "cafe\u{301}z ❤\u{fe0f}");
        assert_eq!(text("e\u{301}\u{302}\ro"), "o");
    }

    #[test]
    fn moves_to_other_lines_lose_nothing() {
        assert_eq!(text("one\r\ntwo\r\n\x1b[2AONE\r\n"), "one\ntwo\nONE\n");
        assert_eq!(text("$ l\r\na b\x1b[1A\x1b[3Gls"), "$ l\na b\n  ls");
        assert_eq!(text("\x1b[H\x1b[2Jtop\x1b[1;5Hbar\x1b[2;1Hnext\x1b[2;1HN"), "top bar\nNext");
        assert_eq!(text("$ vi\r\n\x1b[?1049h\x1b[Hfile\x1b[?1049l$ "), "$ vi\nfile\n$ ");
    }

    #[test]
    fn colors_stay_with_their_characters() {
        let red = |t: &str| format!("<span style=\"color:#cd3131;\">{t}</span>");
        assert_eq!(html("\x1b[31mred\x1b[m\x08\x08E<"), format!("{}E&lt;", red("r")));
        assert_eq!(html("plain\r\x1b[31mPL\x1b[m\r\n"), format!("{}ain\n", red("PL")));
        assert_eq!(html("\x1b[31ma\nb"), format!("{}\n{}", red("a"), red("b")));
        // Other sequences that end in `m` aren't colors.
        assert_eq!(html("\x1b[31m\x1b[>4;1mx\x1b[?4m"), red("x"));
    }

    #[test]
    fn other_sequences_go_even_split_or_cut_off() {
        assert_eq!(text("\x1b[1;32mgreen\x1b[0m\r\nhook:\x1bP$d7b22686f6f6b\x1b\\done \x1b]0;title\x07!\n"), "green\nhook:done !\n");
        assert_eq!(text("\x1b[31mFAILED\x1b(B\x1b[m. 1\x1b[2 q\r\n\x1b(7x"), "FAILED. 1\nx");
        assert_eq!(text("a\x1b]0;title"), "a");
    }

    #[test]
    fn control_and_invisible_characters_are_dropped() {
        // A raw 0x9b (8-bit CSI), U+009B, a bidi override, and a cut off character.
        assert_eq!(text(b"a\x9b31mb\xc2\x9bc\x00\x07\x7f\xe2\x80\xaed\xc3\xa9\xc3"), "a31mbcd\u{e9}");
        assert_eq!(html(b"a\xffb\xc3"), "a\u{fffd}b\u{fffd}");
    }

    #[test]
    fn odd_output_never_panics() {
        let parts: [&[u8]; 30] = [
            b"a", b" ", "日".as_bytes(), "\u{301}".as_bytes(), b"\t", b"\r", b"\n", b"\x08", b"\x1b[A", b"\x1b[B", b"\x1b[3C",
            b"\x1b[2D", b"\x1b[K", b"\x1b[1K", b"\x1b[J", b"\x1b[2P", b"\x1b[2@", b"\x1b[X", b"\x1b7", b"\x1b8", b"\x1b[2;3H",
            b"\x1b[99999999999999999999G", b"\x1b[7G", b"\x1b[1;7m%\x1b[m                         \r", b"\x1bM", b"\xe6",
            b"abcdefgh", b"\x1b[65535A", b"\x1b[2K", b"\x1b[7m",
        ];
        let mut seed = 1u64;
        for cols in [2, 3, 9, 25] {
            let mut lines = Lines::html(cols);
            for _ in 0..50_000 {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                lines.feed(parts[(seed >> 33) as usize % parts.len()]);
                assert!(lines.base % lines.width == 0 && (lines.base..=lines.base + lines.width).contains(&lines.pos));
            }
            lines.finish();
        }
    }
}
