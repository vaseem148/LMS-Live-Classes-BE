//! A class is a few files that only grow: one with the board, one with the voice, one with what the room did. Each of them is
//! a row of records, and every record says when it happened. Whoever reads such a lane from the start to the end is live, and
//! whoever reads it tomorrow has the recording. There is no other format for either.
//!
//! A record is the length of what follows, its kind, the milliseconds since the record before it, and the body. The two
//! numbers are written seven bits at a time, the low ones first.

/// Nothing in a class is larger. A picture from the teacher's screen is the largest thing there is.
pub const MOST: usize = 512 * 1024;
/// Ten hours. A clock that says more is wrong.
pub const LONGEST: u32 = 36_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Record<'a> {
    /// Milliseconds since the class began.
    pub at: u32,
    pub kind: u8,
    pub body: &'a [u8],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// The end is missing. After a crash that is the last record, and nothing else is.
    Torn,
    /// This is no lane, or not from a clock that only goes forward.
    Broken,
}

fn number(bytes: &[u8]) -> Result<(u32, usize), Fault> {
    let mut value = 0_u32;
    for (i, byte) in bytes.iter().take(5).enumerate() {
        let part = u32::from(byte & 0x7f);
        if i == 4 && part > 0x0f {
            return Err(Fault::Broken);
        }
        value |= part << (7 * i);
        if byte & 0x80 == 0 {
            return Ok((value, i + 1));
        }
    }
    Err(if bytes.len() < 5 { Fault::Torn } else { Fault::Broken })
}

fn put(mut value: u32, out: &mut Vec<u8>) {
    while value > 0x7f {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

/// Writes records one after another.
#[derive(Clone, Debug, Default)]
pub struct Writer {
    pub bytes: Vec<u8>,
    last: u32,
}

impl Writer {
    /// Goes on after a record that happened at this time.
    pub fn after(last: u32) -> Self {
        Self { bytes: Vec::new(), last }
    }

    pub fn put(&mut self, at: u32, kind: u8, body: &[u8]) {
        let at = at.max(self.last);
        let mut head = Vec::with_capacity(5);
        put(at - self.last, &mut head);
        put((1 + head.len() + body.len()) as u32, &mut self.bytes);
        self.bytes.push(kind);
        self.bytes.extend(head);
        self.bytes.extend(body);
        self.last = at;
    }
}

/// Reads records one after another. After the first fault there is nothing more to come.
#[derive(Clone, Debug)]
pub struct Reader<'a> {
    bytes: &'a [u8],
    /// Where the next record begins.
    pub place: usize,
    pub at: u32,
    pub fault: Option<Fault>,
}

impl<'a> Reader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self::after(bytes, 0)
    }
    /// The bytes that follow a record of this time.
    pub fn after(bytes: &'a [u8], at: u32) -> Self {
        Self { bytes, place: 0, at, fault: None }
    }

    fn one(&self) -> Result<(Record<'a>, usize), Fault> {
        let rest = &self.bytes[self.place..];
        let (long, head) = number(rest)?;
        let long = long as usize;
        if !(2..=MOST).contains(&long) {
            return Err(Fault::Broken);
        }
        let record = rest.get(head..head + long).ok_or(Fault::Torn)?;
        let (since, used) = number(&record[1..]).map_err(|_| Fault::Broken)?;
        let at = self.at.checked_add(since).filter(|at| *at <= LONGEST).ok_or(Fault::Broken)?;
        Ok((Record { at, kind: record[0], body: &record[1 + used..] }, head + long))
    }
}

impl<'a> Iterator for Reader<'a> {
    type Item = Record<'a>;

    fn next(&mut self) -> Option<Record<'a>> {
        if self.fault.is_some() || self.place == self.bytes.len() {
            return None;
        }
        match self.one() {
            Ok((record, long)) => {
                self.place += long;
                self.at = record.at;
                Some(record)
            }
            Err(fault) => {
                self.fault = Some(fault);
                None
            }
        }
    }
}

/// How much of a file can be used after a crash, and the time of the last record in it.
pub fn whole(bytes: &[u8]) -> (usize, u32) {
    let mut reader = Reader::new(bytes);
    while reader.next().is_some() {}
    (reader.place, reader.at)
}

/// The end of a lane that somebody is writing: how long it is, and when the last thing happened.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct End {
    pub long: usize,
    pub at: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Taken {
    /// So many of the bytes, counted from their end, are new.
    New(usize),
    /// Everything was here already. A sender that has lost its line sends again what it is not sure about.
    Known,
    /// Something is missing in between.
    Gap,
}

impl End {
    /// Takes what a sender has for this place of the lane. What is here already stays as it is.
    pub fn take(&mut self, place: usize, bytes: &[u8]) -> Result<Taken, Fault> {
        if place > self.long {
            return Ok(Taken::Gap);
        }
        let Some(new) = bytes.get(self.long - place..).filter(|new| !new.is_empty()) else {
            return Ok(Taken::Known);
        };
        let mut reader = Reader::after(new, self.at);
        while reader.next().is_some() {}
        match reader.fault {
            Some(fault) => Err(fault),
            None => {
                *self = Self { long: self.long + new.len(), at: reader.at };
                Ok(Taken::New(new.len()))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lane() -> (Vec<(u32, Vec<u8>)>, Vec<u8>) {
        let mut all = Vec::new();
        let mut writer = Writer::default();
        let mut seed = 7_u32;
        let mut next = |most: u32| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) % most
        };
        let mut at = 0;
        for i in 0..400 {
            at += [0, 20, 131, 70_000][next(4) as usize];
            let body: Vec<u8> = (0..next(if i % 50 == 0 { 9_000 } else { 90 })).map(|_| next(256) as u8).collect();
            writer.put(at, next(12) as u8, &body);
            all.push((at, body));
        }
        (all, writer.bytes)
    }

    #[test]
    fn what_is_written_is_read() {
        let (all, bytes) = lane();
        let mut reader = Reader::new(&bytes);
        let read: Vec<_> = reader.by_ref().collect();
        assert_eq!(reader.fault, None);
        assert_eq!(read.len(), all.len());
        for (read, (at, body)) in read.iter().zip(&all) {
            assert_eq!((read.at, read.body), (*at, &body[..]));
        }
    }

    #[test]
    fn a_crash_takes_no_more_than_the_last_record() {
        let (_, bytes) = lane();
        let mut ends = vec![0];
        let mut reader = Reader::new(&bytes);
        while reader.next().is_some() {
            ends.push(reader.place);
        }
        for cut in (0..bytes.len()).step_by(37) {
            let (long, _) = whole(&bytes[..cut]);
            assert_eq!(Some(&long), ends.iter().rfind(|end| **end <= cut), "cut at {cut}");
        }
    }

    #[test]
    fn sending_twice_changes_nothing() {
        let (_, bytes) = lane();
        let mut ends = vec![0];
        let mut reader = Reader::new(&bytes);
        while reader.next().is_some() {
            ends.push(reader.place);
        }
        let mut end = End::default();
        let mut kept: Vec<u8> = Vec::new();
        // A sender that forgets where it was goes back again and again, and sends too much.
        for step in 0..ends.len() {
            let from = ends[step.saturating_sub(step % 7)];
            let to = ends[(step + 3).min(ends.len() - 1)];
            match end.take(from, &bytes[from..to]).unwrap() {
                Taken::New(new) => kept.extend(&bytes[to - new..to]),
                Taken::Known => {}
                Taken::Gap => panic!("a gap at {step}"),
            }
        }
        assert_eq!(kept, bytes);
        assert_eq!(end.long, bytes.len());
        assert_eq!(end.take(bytes.len() + 1, b"x"), Ok(Taken::Gap));
    }

    #[test]
    fn nonsense_does_not_get_in() {
        let mut end = End::default();
        assert_eq!(end.take(0, &[0xff; 40]), Err(Fault::Broken));
        assert_eq!(end.take(0, &[1, 3]), Err(Fault::Broken));
        assert_eq!(end.take(0, &[5, 3]), Err(Fault::Torn));
        let mut writer = Writer::default();
        writer.put(LONGEST, 1, b"the last moment");
        assert!(end.take(0, &writer.bytes).is_ok());
        assert_eq!(end.take(end.long, &[2, 1, 1]), Err(Fault::Broken));
        assert_eq!(end.at, LONGEST);
    }

    #[test]
    fn a_clock_that_goes_back_is_held() {
        let mut writer = Writer::after(500);
        writer.put(400, 1, b"");
        writer.put(700, 1, b"");
        let at: Vec<u32> = Reader::after(&writer.bytes, 500).map(|record| record.at).collect();
        assert_eq!(at, [500, 700]);
    }
}
