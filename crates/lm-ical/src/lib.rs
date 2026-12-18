//! RFC 5545 iCalendar parser/serializer, RRULE expander, iMIP (RFC 6047), and deterministic NL parser.

#![forbid(unsafe_code)]

pub mod imip;
pub mod nl;
pub mod parser;
pub mod rrule;
pub mod tz;
