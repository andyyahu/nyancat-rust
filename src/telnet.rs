use crate::sys;
use crate::terminal::TerminalSize;
use std::io::{self, Write};
use std::time::{Duration, Instant};

const IAC: u8 = 255;
const SEND: u8 = 1;
const TELNET_OPTION_COUNT: usize = 256;

// NAWS is controlled by the remote peer and directly affects per-frame work
// and buffer growth. These limits are deliberately much larger than a normal
// interactive terminal while keeping one reported viewport bounded. The area
// budget is width * height; rendering uses roughly width / 2 * height cells,
// so its actual cell count is lower still.
const MAX_NAWS_WIDTH: u16 = 512;
const MAX_NAWS_HEIGHT: u16 = 256;
const MAX_NAWS_VIEWPORT_AREA: u32 = 65_536;

// A client that stays connected but stops reading would otherwise hold its
// process, and with it one slot of the supervisor's connection budget, in a
// blocking write for as long as it likes. The timeout only runs while a write
// is waiting and the client accepts no bytes at all, so a slow link that
// still drains is unaffected, and a paused client is dropped only after the
// socket buffers have filled up as well.
const WRITE_STALL_TIMEOUT: Duration = Duration::from_secs(30);
// Used once a write has stalled: the smallest timeout the socket accepts, so
// later writes to the same client fail immediately.
const ABANDONED_WRITE_TIMEOUT: Duration = Duration::from_millis(1);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TelnetCommand {
    Se,
    Nop,
    Ip,
    Sb,
    Will,
    Wont,
    Do,
    Dont,
    Iac,
    Unknown(u8),
}

impl TelnetCommand {
    fn from_byte(byte: u8) -> Self {
        match byte {
            240 => Self::Se,
            241 => Self::Nop,
            244 => Self::Ip,
            250 => Self::Sb,
            251 => Self::Will,
            252 => Self::Wont,
            253 => Self::Do,
            254 => Self::Dont,
            255 => Self::Iac,
            byte => Self::Unknown(byte),
        }
    }

    const fn raw(self) -> u8 {
        match self {
            Self::Se => 240,
            Self::Nop => 241,
            Self::Ip => 244,
            Self::Sb => 250,
            Self::Will => 251,
            Self::Wont => 252,
            Self::Do => 253,
            Self::Dont => 254,
            Self::Iac => 255,
            Self::Unknown(byte) => byte,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct TelnetOption(u8);

impl TelnetOption {
    const ECHO: Self = Self(1);
    const SGA: Self = Self(3);
    const TTYPE: Self = Self(24);
    const NAWS: Self = Self(31);
    const LINEMODE: Self = Self(34);
    const NEW_ENVIRON: Self = Self(39);

    const fn new(byte: u8) -> Self {
        Self(byte)
    }

    const fn raw(self) -> u8 {
        self.0
    }

    const fn index(self) -> usize {
        self.0 as usize
    }
}

trait ByteSource {
    fn read_byte(&mut self, deadline: Instant) -> io::Result<Option<u8>>;

    /// Removes and returns the bytes this source has already taken from the
    /// client but not yet handed out through `read_byte`. Never reads more.
    fn take_buffered(&mut self) -> Vec<u8>;
}

struct TimeoutReader {
    buffer: [u8; 1024],
    head: usize,
    tail: usize,
}

impl TimeoutReader {
    fn new() -> Self {
        Self {
            buffer: [0; 1024],
            head: 0,
            tail: 0,
        }
    }
}

impl ByteSource for TimeoutReader {
    fn read_byte(&mut self, deadline: Instant) -> io::Result<Option<u8>> {
        if self.head < self.tail {
            let byte = self.buffer[self.head];
            self.head += 1;
            return Ok(Some(byte));
        }

        loop {
            let now = Instant::now();
            if now >= deadline {
                return Ok(None);
            }

            let timeout = sys::PollTimeout::from_duration(deadline.saturating_duration_since(now));

            match sys::stdin_readiness(timeout)? {
                sys::PollReadiness::Ready => match sys::read_stdin(&mut self.buffer)? {
                    sys::StdinRead::Bytes(bytes_read) => {
                        self.head = 1;
                        self.tail = bytes_read;
                        return Ok(Some(self.buffer[0]));
                    }
                    sys::StdinRead::Eof => return Ok(None),
                    sys::StdinRead::Interrupted => {}
                },
                sys::PollReadiness::Timeout => return Ok(None),
                sys::PollReadiness::Interrupted => {}
            }
        }
    }

    fn take_buffered(&mut self) -> Vec<u8> {
        let buffered = self.buffer[self.head..self.tail].to_vec();
        self.head = self.tail;
        buffered
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SessionEvent {
    Resize(TerminalSize),
    /// The user asked to leave (`q`, Ctrl-C or a telnet Interrupt Process)
    /// and the connection is still open.
    Quit,
    Disconnected,
}

trait SessionSource {
    fn readiness(&mut self) -> io::Result<sys::PollReadiness>;
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<sys::StdinRead>;
}

struct StdinSessionSource;

impl SessionSource for StdinSessionSource {
    fn readiness(&mut self) -> io::Result<sys::PollReadiness> {
        sys::stdin_readiness(sys::PollTimeout::from_duration(Duration::ZERO))
    }

    fn read(&mut self, buffer: &mut [u8]) -> io::Result<sys::StdinRead> {
        sys::read_stdin(buffer)
    }
}

/// Drains client bytes between frames after negotiation has finished, so a
/// telnet client's mid-session window resizes (NAWS) reflow the animation,
/// the user can leave from the keyboard, and a closed connection ends the
/// session instead of piling up unread input. The historical C implementation
/// never reads the connection after negotiation; this is a fork-specific
/// improvement.
///
/// Leaving from the keyboard matters because it is the only exit this side
/// can clean up after: the terminal is restored before the connection closes.
/// When the user ends the connection in their client instead (`^]quit`), the
/// restore sequence has nowhere to go and their terminal stays as the
/// animation left it.
///
/// Negotiation parses through the same instance and then hands it to the
/// render loop, so a command that straddles the end of negotiation is still
/// framed correctly and a key pressed during negotiation is not lost.
pub(crate) struct SessionInput {
    parser: TelnetParser,
    quit_requested: bool,
}

/// Upper bound on stdin reads drained per frame, so a flooding client cannot
/// starve rendering; whatever remains waits in the kernel buffer.
const MAX_READS_PER_POLL: usize = 4;

impl SessionInput {
    fn new() -> Self {
        Self {
            parser: TelnetParser::new(),
            quit_requested: false,
        }
    }

    /// Parses one client byte. A request to leave is remembered here, for
    /// the next `poll` to report, whichever caller happened to see it.
    fn push(&mut self, byte: u8) -> Option<TelnetEvent> {
        // Only plain data counts as a key press. The same byte values inside
        // a command, an option or a subnegotiation payload (a terminal type
        // such as "qansi", say) are protocol, not typing.
        let typed = self.parser.expects_data() && byte != IAC;
        let event = self.parser.push(byte);
        if typed && is_quit_key(byte) || event == Some(TelnetEvent::Command(TelnetCommand::Ip)) {
            self.quit_requested = true;
        }
        event
    }

    /// Parses a chunk of client bytes and returns the last valid window-size
    /// update it contains, if any. Other telnet traffic is consumed for
    /// framing but otherwise ignored, apart from a request to leave.
    fn feed(&mut self, bytes: &[u8]) -> Option<TerminalSize> {
        let mut resized = None;
        for &byte in bytes {
            if let Some(TelnetEvent::Subnegotiation(payload)) = self.push(byte) {
                if let Some(Subnegotiation::WindowSize(size)) = parse_subnegotiation(&payload) {
                    resized = Some(size);
                }
            }
        }
        resized
    }

    /// Non-blocking drain of pending client input. EOF means the client
    /// disconnected cleanly; poll and read failures remain runtime errors.
    /// A request to leave wins over a window-size update in the same drain.
    pub(crate) fn poll(&mut self) -> io::Result<Option<SessionEvent>> {
        self.poll_with_source(&mut StdinSessionSource)
    }

    fn poll_with_source(
        &mut self,
        source: &mut impl SessionSource,
    ) -> io::Result<Option<SessionEvent>> {
        let mut buffer = [0u8; 1024];
        let mut resized = None;

        for _ in 0..MAX_READS_PER_POLL {
            if self.quit_requested {
                break;
            }
            match source.readiness()? {
                sys::PollReadiness::Ready => match source.read(&mut buffer)? {
                    sys::StdinRead::Bytes(count) => {
                        if let Some(size) = self.feed(&buffer[..count]) {
                            resized = Some(size);
                        }
                    }
                    sys::StdinRead::Eof => return Ok(Some(SessionEvent::Disconnected)),
                    sys::StdinRead::Interrupted => break,
                },
                sys::PollReadiness::Timeout | sys::PollReadiness::Interrupted => break,
            }
        }

        if self.quit_requested {
            return Ok(Some(SessionEvent::Quit));
        }
        Ok(resized.map(SessionEvent::Resize))
    }
}

/// Keys that end a telnet session: `q` as in most full-screen programs, and
/// Ctrl-C, which a client in character mode sends as a plain ETX byte. (A
/// client that handles its interrupt key locally sends IAC IP instead.)
const fn is_quit_key(byte: u8) -> bool {
    const CTRL_C: u8 = 0x03;
    matches!(byte, b'q' | b'Q' | CTRL_C)
}

struct TelnetState {
    options: OptionCommandTable,
    willack: OptionCommandTable,
    do_set: OptionCommandTable,
    will_set: OptionCommandTable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct OptionCommandTable([Option<TelnetCommand>; TELNET_OPTION_COUNT]);

impl OptionCommandTable {
    const fn new() -> Self {
        Self([None; TELNET_OPTION_COUNT])
    }

    fn get(&self, option: TelnetOption) -> Option<TelnetCommand> {
        self.0[option.index()]
    }

    fn set(&mut self, option: TelnetOption, command: TelnetCommand) {
        self.0[option.index()] = Some(command);
    }

    fn clear(&mut self, option: TelnetOption) {
        self.0[option.index()] = None;
    }

    fn get_or_set(&mut self, option: TelnetOption, command: TelnetCommand) -> TelnetCommand {
        if let Some(existing) = self.get(option) {
            existing
        } else {
            self.set(option, command);
            command
        }
    }
}

impl TelnetState {
    fn new() -> Self {
        let mut state = Self {
            options: OptionCommandTable::new(),
            willack: OptionCommandTable::new(),
            do_set: OptionCommandTable::new(),
            will_set: OptionCommandTable::new(),
        };

        state.options.set(TelnetOption::ECHO, TelnetCommand::Wont);
        state.options.set(TelnetOption::SGA, TelnetCommand::Will);
        state
            .options
            .set(TelnetOption::NEW_ENVIRON, TelnetCommand::Wont);
        state.willack.set(TelnetOption::ECHO, TelnetCommand::Do);
        state.willack.set(TelnetOption::SGA, TelnetCommand::Do);
        state.willack.set(TelnetOption::NAWS, TelnetCommand::Do);
        state.willack.set(TelnetOption::TTYPE, TelnetCommand::Do);
        state
            .willack
            .set(TelnetOption::LINEMODE, TelnetCommand::Dont);
        state
            .willack
            .set(TelnetOption::NEW_ENVIRON, TelnetCommand::Do);

        state
    }

    fn push_command(&mut self, out: &mut Vec<u8>, command: TelnetCommand) {
        out.extend_from_slice(&[IAC, command.raw()]);
    }

    fn push_option_command(
        &mut self,
        out: &mut Vec<u8>,
        command: TelnetCommand,
        option: TelnetOption,
    ) {
        match command {
            TelnetCommand::Do | TelnetCommand::Dont => {
                let current = self.do_set.get(option);
                if current != Some(command) {
                    self.do_set.set(option, command);
                    out.extend_from_slice(&[IAC, command.raw(), option.raw()]);
                }
            }
            TelnetCommand::Will | TelnetCommand::Wont => {
                let current = self.will_set.get(option);
                if current != Some(command) {
                    self.will_set.set(option, command);
                    out.extend_from_slice(&[IAC, command.raw(), option.raw()]);
                }
            }
            _ => self.push_command(out, command),
        }
    }
}

#[derive(Debug, Default, Eq, PartialEq)]
pub(crate) struct TelnetInfo {
    pub(crate) term: Option<String>,
    pub(crate) size: Option<TerminalSize>,
}

/// The outcome of negotiation: what the client reported about its terminal,
/// plus the input state the render loop continues from.
pub(crate) struct TelnetSession {
    pub(crate) info: TelnetInfo,
    pub(crate) input: SessionInput,
}

#[derive(Debug, Eq, PartialEq)]
enum Subnegotiation {
    TerminalType(String),
    WindowSize(TerminalSize),
}

fn parse_subnegotiation(bytes: &[u8]) -> Option<Subnegotiation> {
    match bytes.first().copied().map(TelnetOption::new) {
        Some(TelnetOption::TTYPE) if bytes.len() >= 2 => Some(Subnegotiation::TerminalType(
            String::from_utf8_lossy(&bytes[2..]).into_owned(),
        )),
        Some(TelnetOption::NAWS) if bytes.len() >= 5 => {
            let width = u16::from_be_bytes([bytes[1], bytes[2]]);
            let height = u16::from_be_bytes([bytes[3], bytes[4]]);
            let viewport_area = u32::from(width) * u32::from(height);

            if width > MAX_NAWS_WIDTH
                || height > MAX_NAWS_HEIGHT
                || viewport_area > MAX_NAWS_VIEWPORT_AREA
            {
                return None;
            }

            TerminalSize::try_new(i32::from(width), i32::from(height))
                .map(Subnegotiation::WindowSize)
        }
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TelnetParserState {
    Data,
    DataIac,
    CommandOption {
        command: TelnetCommand,
        in_subnegotiation: bool,
    },
    Subnegotiation,
    SubnegotiationIac,
}

#[derive(Debug, Eq, PartialEq)]
enum TelnetEvent {
    Command(TelnetCommand),
    Negotiation {
        command: TelnetCommand,
        option: TelnetOption,
    },
    Subnegotiation(Vec<u8>),
}

struct TelnetParser {
    state: TelnetParserState,
    sb: Vec<u8>,
}

impl TelnetParser {
    fn new() -> Self {
        Self {
            state: TelnetParserState::Data,
            sb: Vec::with_capacity(1024),
        }
    }

    /// Whether the next byte is plain client data (or the IAC that starts a
    /// command) rather than part of a command already under way.
    fn expects_data(&self) -> bool {
        self.state == TelnetParserState::Data
    }

    fn push(&mut self, byte: u8) -> Option<TelnetEvent> {
        match self.state {
            TelnetParserState::Data => {
                if byte == IAC {
                    self.state = TelnetParserState::DataIac;
                }
                None
            }
            TelnetParserState::DataIac => self.handle_iac(byte, false),
            TelnetParserState::CommandOption {
                command,
                in_subnegotiation,
            } => {
                self.state = if in_subnegotiation {
                    TelnetParserState::Subnegotiation
                } else {
                    TelnetParserState::Data
                };
                Some(TelnetEvent::Negotiation {
                    command,
                    option: TelnetOption::new(byte),
                })
            }
            TelnetParserState::Subnegotiation => {
                if byte == IAC {
                    self.state = TelnetParserState::SubnegotiationIac;
                } else if self.sb.len() < 1023 {
                    self.sb.push(byte);
                }
                None
            }
            TelnetParserState::SubnegotiationIac => self.handle_iac(byte, true),
        }
    }

    fn handle_iac(&mut self, byte: u8, in_subnegotiation: bool) -> Option<TelnetEvent> {
        let command = TelnetCommand::from_byte(byte);
        match command {
            TelnetCommand::Se if in_subnegotiation => {
                self.state = TelnetParserState::Data;
                let bytes = self.sb.clone();
                self.sb.clear();
                Some(TelnetEvent::Subnegotiation(bytes))
            }
            TelnetCommand::Se => {
                self.state = TelnetParserState::Data;
                None
            }
            TelnetCommand::Nop => {
                self.state = if in_subnegotiation {
                    TelnetParserState::Subnegotiation
                } else {
                    TelnetParserState::Data
                };
                Some(TelnetEvent::Command(TelnetCommand::Nop))
            }
            // Interrupt Process only means something between commands; inside
            // a subnegotiation it falls through to the unknown-command arm.
            TelnetCommand::Ip if !in_subnegotiation => {
                self.state = TelnetParserState::Data;
                Some(TelnetEvent::Command(TelnetCommand::Ip))
            }
            TelnetCommand::Will | TelnetCommand::Wont | TelnetCommand::Do | TelnetCommand::Dont => {
                self.state = TelnetParserState::CommandOption {
                    command,
                    in_subnegotiation,
                };
                None
            }
            TelnetCommand::Sb => {
                self.state = TelnetParserState::Subnegotiation;
                self.sb.clear();
                None
            }
            TelnetCommand::Iac => {
                if in_subnegotiation {
                    self.state = TelnetParserState::Subnegotiation;
                    if self.sb.len() < 1023 {
                        self.sb.push(IAC);
                    }
                } else {
                    self.state = TelnetParserState::Data;
                }
                None
            }
            _ => {
                self.state = if in_subnegotiation {
                    TelnetParserState::Subnegotiation
                } else {
                    TelnetParserState::Data
                };
                None
            }
        }
    }
}

#[derive(Debug, Default, Eq, PartialEq)]
struct NegotiationStep {
    output: Vec<u8>,
    made_progress: bool,
}

struct TelnetNegotiation {
    state: TelnetState,
    info: TelnetInfo,
    got_ttype: bool,
    got_naws: bool,
}

impl TelnetNegotiation {
    fn new() -> Self {
        Self {
            state: TelnetState::new(),
            info: TelnetInfo::default(),
            got_ttype: false,
            got_naws: false,
        }
    }

    fn initial_output(&mut self) -> Vec<u8> {
        let mut output = Vec::new();

        for option in 0..=255u8 {
            let option = TelnetOption::new(option);
            if let Some(command) = self.state.options.get(option) {
                self.state.push_option_command(&mut output, command, option);
            }
            if let Some(command) = self.state.willack.get(option) {
                self.state.push_option_command(&mut output, command, option);
            }
        }

        output
    }

    fn is_complete(&self) -> bool {
        self.got_ttype && self.got_naws
    }

    fn into_info(self) -> TelnetInfo {
        self.info
    }

    fn handle_event(&mut self, event: TelnetEvent) -> NegotiationStep {
        let mut step = NegotiationStep::default();

        match event {
            TelnetEvent::Command(TelnetCommand::Nop) => {
                self.state
                    .push_command(&mut step.output, TelnetCommand::Nop);
            }
            TelnetEvent::Command(_) => {}
            TelnetEvent::Negotiation { command, option } => match command {
                TelnetCommand::Will | TelnetCommand::Wont => {
                    self.handle_will_wont(command, option, &mut step.output)
                }
                TelnetCommand::Do | TelnetCommand::Dont => {
                    self.handle_do_dont(command, option, &mut step.output)
                }
                _ => {}
            },
            TelnetEvent::Subnegotiation(bytes) => {
                if self.handle_subnegotiation(&bytes) {
                    step.made_progress = true;
                }
            }
        }

        step
    }

    fn handle_will_wont(
        &mut self,
        command: TelnetCommand,
        option: TelnetOption,
        output: &mut Vec<u8>,
    ) {
        if command == TelnetCommand::Wont {
            // WONT is already the negative state; acknowledge it silently and
            // clear the transmit cache so a later WILL gets a fresh policy
            // response instead of being mistaken for an old acknowledgement.
            self.state.do_set.clear(option);
            return;
        }

        let response = self.state.willack.get_or_set(option, TelnetCommand::Dont);
        self.state.push_option_command(output, response, option);

        if command == TelnetCommand::Will && option == TelnetOption::TTYPE {
            output.extend_from_slice(&[
                IAC,
                TelnetCommand::Sb.raw(),
                TelnetOption::TTYPE.raw(),
                SEND,
                IAC,
                TelnetCommand::Se.raw(),
            ]);
        }
    }

    fn handle_do_dont(
        &mut self,
        command: TelnetCommand,
        option: TelnetOption,
        output: &mut Vec<u8>,
    ) {
        if command == TelnetCommand::Dont {
            // As above, a negative command needs no negative acknowledgement.
            self.state.will_set.clear(option);
            return;
        }

        let response = self.state.options.get_or_set(option, TelnetCommand::Wont);
        self.state.push_option_command(output, response, option);
    }

    fn handle_subnegotiation(&mut self, bytes: &[u8]) -> bool {
        match parse_subnegotiation(bytes) {
            Some(Subnegotiation::TerminalType(term)) => {
                let made_progress = !self.got_ttype;
                self.info.term = Some(term);
                self.got_ttype = true;
                made_progress
            }
            Some(Subnegotiation::WindowSize(size)) => {
                let made_progress = !self.got_naws;
                self.info.size = Some(size);
                self.got_naws = true;
                made_progress
            }
            None => false,
        }
    }
}

pub(crate) fn negotiate_telnet(out: &mut impl Write) -> io::Result<TelnetSession> {
    // Telnet mode is normally handed a connected socket (socket activation,
    // inetd). When stdout is something else, e.g. a file in the smoke tests,
    // there is no send timeout to arm and writes behave as before.
    let _ = sys::set_stdout_send_timeout(WRITE_STALL_TIMEOUT);

    let mut input = TimeoutReader::new();
    negotiate_telnet_with_source(out, &mut input)
}

/// Whether `error` is a blocking write that ran into the send timeout (or the
/// transport's own timeout): the client is unreachable or has stopped reading.
pub(crate) fn is_write_stall(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

/// Call before tearing a session down on `error`. After a stalled write
/// nothing more will reach this client, so let the terminal restore and the
/// final stdout flush fail at once instead of each waiting out another full
/// stall timeout.
pub(crate) fn stop_waiting_for_stalled_client(error: &io::Error) {
    if is_write_stall(error) {
        let _ = sys::set_stdout_send_timeout(ABANDONED_WRITE_TIMEOUT);
    }
}

fn negotiate_telnet_with_source(
    out: &mut impl Write,
    input: &mut impl ByteSource,
) -> io::Result<TelnetSession> {
    let mut negotiation = TelnetNegotiation::new();
    out.write_all(&negotiation.initial_output())?;
    out.flush()?;

    let mut session_input = SessionInput::new();
    let mut deadline = Instant::now() + Duration::from_secs(1);

    while !negotiation.is_complete() {
        let Some(byte) = input.read_byte(deadline)? else {
            break;
        };

        let Some(event) = session_input.push(byte) else {
            continue;
        };
        let step = negotiation.handle_event(event);

        if !step.output.is_empty() {
            out.write_all(&step.output)?;
            out.flush()?;
        }
        // Only newly learned information earns more time. Repeating one valid
        // subnegotiation while withholding the other cannot keep the session
        // in negotiation forever.
        if step.made_progress {
            deadline = Instant::now() + Duration::from_secs(2);
        }
    }

    let mut info = negotiation.into_info();
    // The reader fetches client bytes in chunks, so it may already hold input
    // that arrived right behind the answers that completed negotiation, such
    // as a window-size update sent in the same segment. Treat those bytes
    // like any later session input instead of dropping them with the reader.
    if let Some(size) = session_input.feed(&input.take_buffered()) {
        info.size = Some(size);
    }

    Ok(TelnetSession {
        info,
        input: session_input,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parser_events(bytes: &[u8]) -> Vec<TelnetEvent> {
        let mut parser = TelnetParser::new();
        bytes.iter().filter_map(|byte| parser.push(*byte)).collect()
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack
            .windows(needle.len())
            .any(|window| window == needle)
    }

    fn command(command: TelnetCommand) -> u8 {
        command.raw()
    }

    fn option(option: TelnetOption) -> u8 {
        option.raw()
    }

    fn option_command(command: TelnetCommand, option: TelnetOption) -> [u8; 3] {
        [IAC, command.raw(), option.raw()]
    }

    fn terminal_type_send() -> [u8; 6] {
        [
            IAC,
            command(TelnetCommand::Sb),
            option(TelnetOption::TTYPE),
            SEND,
            IAC,
            command(TelnetCommand::Se),
        ]
    }

    fn naws_payload(width: u16, height: u16) -> [u8; 5] {
        let [width_hi, width_lo] = width.to_be_bytes();
        let [height_hi, height_lo] = height.to_be_bytes();
        [
            option(TelnetOption::NAWS),
            width_hi,
            width_lo,
            height_hi,
            height_lo,
        ]
    }

    struct ScriptedByteSource {
        bytes: Vec<u8>,
        position: usize,
    }

    impl ScriptedByteSource {
        fn new(bytes: Vec<u8>) -> Self {
            Self { bytes, position: 0 }
        }
    }

    impl ByteSource for ScriptedByteSource {
        fn read_byte(&mut self, _deadline: Instant) -> io::Result<Option<u8>> {
            let Some(byte) = self.bytes.get(self.position).copied() else {
                return Ok(None);
            };
            self.position += 1;
            Ok(Some(byte))
        }

        fn take_buffered(&mut self) -> Vec<u8> {
            let buffered = self.bytes[self.position..].to_vec();
            self.position = self.bytes.len();
            buffered
        }
    }

    fn scripted_handshake(width: u16, height: u16) -> Vec<u8> {
        let mut bytes = vec![
            IAC,
            command(TelnetCommand::Will),
            option(TelnetOption::TTYPE),
            IAC,
            command(TelnetCommand::Sb),
            option(TelnetOption::TTYPE),
            0,
        ];
        bytes.extend_from_slice(b"xterm");
        bytes.extend_from_slice(&[IAC, command(TelnetCommand::Se)]);
        bytes.extend(naws(width, height));
        bytes
    }

    #[test]
    fn parses_terminal_type_subnegotiation() {
        assert_eq!(
            parse_subnegotiation(&[option(TelnetOption::TTYPE), 0, b'x', b't', b'e', b'r', b'm']),
            Some(Subnegotiation::TerminalType("xterm".to_string()))
        );
    }

    #[test]
    fn parses_window_size_subnegotiation() {
        assert_eq!(
            parse_subnegotiation(&naws_payload(120, 40)),
            Some(Subnegotiation::WindowSize(TerminalSize::new(120, 40)))
        );
    }

    #[test]
    fn accepts_window_sizes_at_remote_viewport_limits() {
        for (width, height) in [(MAX_NAWS_WIDTH, 128), (256, MAX_NAWS_HEIGHT)] {
            assert_eq!(
                parse_subnegotiation(&naws_payload(width, height)),
                Some(Subnegotiation::WindowSize(TerminalSize::new(width, height)))
            );
            assert_eq!(u32::from(width) * u32::from(height), MAX_NAWS_VIEWPORT_AREA);
        }
    }

    #[test]
    fn ignores_window_sizes_over_remote_viewport_limits() {
        // Check each independent limit plus a pair that fits both axes but
        // exceeds their combined area budget.
        for (width, height) in [
            (MAX_NAWS_WIDTH + 1, 1),
            (1, MAX_NAWS_HEIGHT + 1),
            (400, 200),
            (10_000, 10_000),
        ] {
            assert_eq!(parse_subnegotiation(&naws_payload(width, height)), None);
        }
    }

    #[test]
    fn ignores_zero_window_size_subnegotiation() {
        assert_eq!(
            parse_subnegotiation(&[option(TelnetOption::NAWS), 0, 0, 0, 40]),
            None
        );
        assert_eq!(
            parse_subnegotiation(&[option(TelnetOption::NAWS), 0, 120, 0, 0]),
            None
        );
    }

    #[test]
    fn ignores_incomplete_or_unknown_subnegotiation() {
        assert_eq!(parse_subnegotiation(&[]), None);
        assert_eq!(parse_subnegotiation(&[option(TelnetOption::TTYPE)]), None);
        assert_eq!(
            parse_subnegotiation(&[option(TelnetOption::NAWS), 0, 80, 0]),
            None
        );
        assert_eq!(
            parse_subnegotiation(&[option(TelnetOption::NEW_ENVIRON), 0]),
            None
        );
    }

    #[test]
    fn parser_emits_negotiation_commands() {
        assert_eq!(
            parser_events(&[
                IAC,
                command(TelnetCommand::Will),
                option(TelnetOption::TTYPE)
            ]),
            vec![TelnetEvent::Negotiation {
                command: TelnetCommand::Will,
                option: TelnetOption::TTYPE,
            }]
        );
    }

    #[test]
    fn parser_emits_subnegotiation_payloads() {
        assert_eq!(
            parser_events(&[
                IAC,
                command(TelnetCommand::Sb),
                option(TelnetOption::NAWS),
                0,
                80,
                0,
                24,
                IAC,
                command(TelnetCommand::Se)
            ]),
            vec![TelnetEvent::Subnegotiation(vec![
                option(TelnetOption::NAWS),
                0,
                80,
                0,
                24
            ])]
        );
    }

    #[test]
    fn parser_ignores_subnegotiation_end_outside_subnegotiation() {
        assert_eq!(
            parser_events(&[IAC, command(TelnetCommand::Se)]),
            Vec::<TelnetEvent>::new()
        );
        assert_eq!(
            parser_events(&[
                IAC,
                command(TelnetCommand::Sb),
                option(TelnetOption::TTYPE),
                0,
                b'x',
                IAC,
                command(TelnetCommand::Se),
                IAC,
                command(TelnetCommand::Se)
            ]),
            vec![TelnetEvent::Subnegotiation(vec![
                option(TelnetOption::TTYPE),
                0,
                b'x'
            ])]
        );
    }

    #[test]
    fn parser_keeps_subnegotiation_mode_after_embedded_commands() {
        assert_eq!(
            parser_events(&[
                IAC,
                command(TelnetCommand::Sb),
                b'a',
                IAC,
                command(TelnetCommand::Nop),
                b'b',
                IAC,
                command(TelnetCommand::Se)
            ]),
            vec![
                TelnetEvent::Command(TelnetCommand::Nop),
                TelnetEvent::Subnegotiation(vec![b'a', b'b']),
            ]
        );
    }

    #[test]
    fn parser_emits_interrupt_process_between_commands_only() {
        assert_eq!(
            parser_events(&[IAC, command(TelnetCommand::Ip)]),
            vec![TelnetEvent::Command(TelnetCommand::Ip)]
        );
        assert_eq!(
            parser_events(&[
                IAC,
                command(TelnetCommand::Sb),
                b'a',
                IAC,
                command(TelnetCommand::Ip),
                b'b',
                IAC,
                command(TelnetCommand::Se)
            ]),
            vec![TelnetEvent::Subnegotiation(vec![b'a', b'b'])]
        );
    }

    #[test]
    fn parser_ignores_escaped_iac_data() {
        assert_eq!(parser_events(&[IAC, IAC]), Vec::<TelnetEvent>::new());
    }

    #[test]
    fn parser_keeps_escaped_iac_inside_subnegotiation() {
        assert_eq!(
            parser_events(&[
                IAC,
                command(TelnetCommand::Sb),
                option(TelnetOption::TTYPE),
                0,
                b'x',
                IAC,
                IAC,
                b'y',
                IAC,
                command(TelnetCommand::Se)
            ]),
            vec![TelnetEvent::Subnegotiation(vec![
                option(TelnetOption::TTYPE),
                0,
                b'x',
                IAC,
                b'y'
            ])]
        );
    }

    #[test]
    fn initial_output_advertises_supported_options() {
        let mut negotiation = TelnetNegotiation::new();
        let output = negotiation.initial_output();

        assert!(contains(
            &output,
            &option_command(TelnetCommand::Wont, TelnetOption::ECHO)
        ));
        assert!(contains(
            &output,
            &option_command(TelnetCommand::Will, TelnetOption::SGA)
        ));
        assert!(contains(
            &output,
            &option_command(TelnetCommand::Do, TelnetOption::TTYPE)
        ));
        assert!(contains(
            &output,
            &option_command(TelnetCommand::Do, TelnetOption::NAWS)
        ));
        assert!(contains(
            &output,
            &option_command(TelnetCommand::Dont, TelnetOption::LINEMODE)
        ));
        assert!(contains(
            &output,
            &option_command(TelnetCommand::Wont, TelnetOption::NEW_ENVIRON)
        ));
    }

    #[test]
    fn option_command_table_tracks_commands_by_telnet_option() {
        let mut table = OptionCommandTable::new();
        let unknown = TelnetOption::new(200);

        assert_eq!(table.get(unknown), None);
        table.set(unknown, TelnetCommand::Wont);
        assert_eq!(table.get(unknown), Some(TelnetCommand::Wont));
        assert_eq!(
            table.get_or_set(unknown, TelnetCommand::Will),
            TelnetCommand::Wont
        );

        let other = TelnetOption::new(201);
        assert_eq!(
            table.get_or_set(other, TelnetCommand::Will),
            TelnetCommand::Will
        );
        assert_eq!(table.get(other), Some(TelnetCommand::Will));
    }

    #[test]
    fn will_ttype_requests_terminal_type() {
        let mut negotiation = TelnetNegotiation::new();
        let _ = negotiation.initial_output();

        let step = negotiation.handle_event(TelnetEvent::Negotiation {
            command: TelnetCommand::Will,
            option: TelnetOption::TTYPE,
        });

        assert_eq!(step.output, terminal_type_send());
        assert!(!step.made_progress);
    }

    #[test]
    fn unknown_options_receive_correct_negative_responses() {
        let unknown = TelnetOption::new(200);
        let mut negotiation = TelnetNegotiation::new();
        let _ = negotiation.initial_output();

        let step = negotiation.handle_event(TelnetEvent::Negotiation {
            command: TelnetCommand::Will,
            option: unknown,
        });

        assert_eq!(step.output, option_command(TelnetCommand::Dont, unknown));

        let step = negotiation.handle_event(TelnetEvent::Negotiation {
            command: TelnetCommand::Do,
            option: unknown,
        });

        assert_eq!(step.output, option_command(TelnetCommand::Wont, unknown));
    }

    #[test]
    fn negative_option_commands_are_not_acknowledged() {
        let unknown = TelnetOption::new(200);
        let mut negotiation = TelnetNegotiation::new();
        let _ = negotiation.initial_output();

        for command in [TelnetCommand::Wont, TelnetCommand::Dont] {
            let step = negotiation.handle_event(TelnetEvent::Negotiation {
                command,
                option: unknown,
            });
            assert!(step.output.is_empty());
        }

        // Clearing the transmit cache lets a later positive state transition
        // receive the appropriate policy response.
        let step = negotiation.handle_event(TelnetEvent::Negotiation {
            command: TelnetCommand::Will,
            option: unknown,
        });
        assert_eq!(step.output, option_command(TelnetCommand::Dont, unknown));

        let step = negotiation.handle_event(TelnetEvent::Negotiation {
            command: TelnetCommand::Do,
            option: unknown,
        });
        assert_eq!(step.output, option_command(TelnetCommand::Wont, unknown));
    }

    #[test]
    fn subnegotiation_updates_telnet_info() {
        let mut negotiation = TelnetNegotiation::new();

        let step = negotiation.handle_event(TelnetEvent::Subnegotiation(vec![
            option(TelnetOption::TTYPE),
            0,
            b'v',
            b't',
            b'1',
            b'0',
            b'0',
        ]));

        assert!(step.made_progress);
        assert_eq!(negotiation.info.term.as_deref(), Some("vt100"));
        assert!(!negotiation.is_complete());

        let step = negotiation.handle_event(TelnetEvent::Subnegotiation(vec![
            option(TelnetOption::TTYPE),
            0,
            b'x',
            b't',
            b'e',
            b'r',
            b'm',
        ]));

        assert!(!step.made_progress);
        assert_eq!(negotiation.info.term.as_deref(), Some("xterm"));
        assert!(!negotiation.is_complete());

        let step = negotiation.handle_event(TelnetEvent::Subnegotiation(vec![
            option(TelnetOption::NAWS),
            0,
            80,
            0,
            24,
        ]));

        assert!(step.made_progress);
        assert_eq!(negotiation.info.size, Some(TerminalSize::new(80, 24)));
        assert!(negotiation.is_complete());
    }

    #[test]
    fn negotiate_telnet_reads_scripted_terminal_info() {
        let mut input = ScriptedByteSource::new(vec![
            IAC,
            command(TelnetCommand::Will),
            option(TelnetOption::TTYPE),
            IAC,
            command(TelnetCommand::Sb),
            option(TelnetOption::TTYPE),
            0,
            b'x',
            b't',
            b'e',
            b'r',
            b'm',
            IAC,
            command(TelnetCommand::Se),
            IAC,
            command(TelnetCommand::Sb),
            option(TelnetOption::NAWS),
            0,
            100,
            0,
            40,
            IAC,
            command(TelnetCommand::Se),
        ]);
        let mut output = Vec::new();

        let info = negotiate_telnet_with_source(&mut output, &mut input)
            .unwrap()
            .info;

        assert_eq!(info.term.as_deref(), Some("xterm"));
        assert_eq!(info.size, Some(TerminalSize::new(100, 40)));
        assert!(contains(
            &output,
            &option_command(TelnetCommand::Do, TelnetOption::TTYPE)
        ));
        assert!(contains(
            &output,
            &option_command(TelnetCommand::Do, TelnetOption::NAWS)
        ));
        assert!(contains(&output, &terminal_type_send()));
    }

    #[test]
    fn negotiate_telnet_stops_when_scripted_input_ends() {
        let mut input = ScriptedByteSource::new(Vec::new());
        let mut output = Vec::new();

        let info = negotiate_telnet_with_source(&mut output, &mut input)
            .unwrap()
            .info;

        assert_eq!(info, TelnetInfo::default());
        assert!(contains(
            &output,
            &option_command(TelnetCommand::Do, TelnetOption::TTYPE)
        ));
        assert!(contains(
            &output,
            &option_command(TelnetCommand::Do, TelnetOption::NAWS)
        ));
    }

    #[test]
    fn negotiation_applies_window_size_read_ahead_with_the_handshake() {
        let mut script = scripted_handshake(80, 24);
        script.extend(naws(40, 12));
        let mut input = ScriptedByteSource::new(script);
        let mut output = Vec::new();

        let session = negotiate_telnet_with_source(&mut output, &mut input).unwrap();

        assert_eq!(session.info.term.as_deref(), Some("xterm"));
        assert_eq!(session.info.size, Some(TerminalSize::new(40, 12)));
    }

    #[test]
    fn negotiation_ignores_oversized_window_size_read_ahead() {
        let mut script = scripted_handshake(80, 24);
        script.extend(naws(MAX_NAWS_WIDTH + 1, 24));
        let mut input = ScriptedByteSource::new(script);
        let mut output = Vec::new();

        let session = negotiate_telnet_with_source(&mut output, &mut input).unwrap();

        assert_eq!(session.info.size, Some(TerminalSize::new(80, 24)));
    }

    #[test]
    fn session_input_finishes_a_command_split_across_negotiation_end() {
        let update = naws(40, 12);
        let (read_ahead, later) = update.split_at(5);
        let mut script = scripted_handshake(80, 24);
        script.extend_from_slice(read_ahead);
        let mut input = ScriptedByteSource::new(script);
        let mut output = Vec::new();

        let mut session = negotiate_telnet_with_source(&mut output, &mut input).unwrap();

        assert_eq!(session.info.size, Some(TerminalSize::new(80, 24)));
        assert_eq!(session.input.feed(later), Some(TerminalSize::new(40, 12)));
    }

    fn naws(width: u16, height: u16) -> Vec<u8> {
        let mut bytes = vec![IAC, command(TelnetCommand::Sb)];
        bytes.extend_from_slice(&naws_payload(width, height));
        bytes.extend_from_slice(&[IAC, command(TelnetCommand::Se)]);
        bytes
    }

    enum ScriptedSessionRead {
        Bytes(Vec<u8>),
        Eof,
        Interrupted,
        Error(io::Error),
    }

    struct ScriptedSessionSource {
        readiness: std::collections::VecDeque<io::Result<sys::PollReadiness>>,
        reads: std::collections::VecDeque<ScriptedSessionRead>,
        read_calls: usize,
    }

    impl ScriptedSessionSource {
        fn new(
            readiness: Vec<io::Result<sys::PollReadiness>>,
            reads: Vec<ScriptedSessionRead>,
        ) -> Self {
            Self {
                readiness: readiness.into(),
                reads: reads.into(),
                read_calls: 0,
            }
        }
    }

    impl SessionSource for ScriptedSessionSource {
        fn readiness(&mut self) -> io::Result<sys::PollReadiness> {
            self.readiness
                .pop_front()
                .unwrap_or(Ok(sys::PollReadiness::Timeout))
        }

        fn read(&mut self, buffer: &mut [u8]) -> io::Result<sys::StdinRead> {
            self.read_calls += 1;
            match self.reads.pop_front().expect("unexpected scripted read") {
                ScriptedSessionRead::Bytes(bytes) => {
                    assert!(bytes.len() <= buffer.len());
                    buffer[..bytes.len()].copy_from_slice(&bytes);
                    Ok(sys::StdinRead::Bytes(bytes.len()))
                }
                ScriptedSessionRead::Eof => Ok(sys::StdinRead::Eof),
                ScriptedSessionRead::Interrupted => Ok(sys::StdinRead::Interrupted),
                ScriptedSessionRead::Error(error) => Err(error),
            }
        }
    }

    #[test]
    fn session_poll_propagates_readiness_errors_exactly() {
        let expected = io::Error::new(io::ErrorKind::PermissionDenied, "readiness sentinel");
        let mut source = ScriptedSessionSource::new(vec![Err(expected)], Vec::new());
        let mut input = SessionInput::new();

        let error = input.poll_with_source(&mut source).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(error.to_string(), "readiness sentinel");
        assert_eq!(source.read_calls, 0);
    }

    #[test]
    fn session_poll_propagates_read_errors_exactly() {
        let expected = io::Error::new(io::ErrorKind::InvalidData, "read sentinel");
        let mut source = ScriptedSessionSource::new(
            vec![Ok(sys::PollReadiness::Ready)],
            vec![ScriptedSessionRead::Error(expected)],
        );
        let mut input = SessionInput::new();

        let error = input.poll_with_source(&mut source).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(error.to_string(), "read sentinel");
        assert_eq!(source.read_calls, 1);
    }

    #[test]
    fn session_poll_reports_eof_as_disconnect() {
        let mut source = ScriptedSessionSource::new(
            vec![Ok(sys::PollReadiness::Ready)],
            vec![ScriptedSessionRead::Eof],
        );
        let mut input = SessionInput::new();

        assert_eq!(
            input.poll_with_source(&mut source).unwrap(),
            Some(SessionEvent::Disconnected)
        );
        assert_eq!(source.read_calls, 1);
    }

    #[test]
    fn session_poll_stops_cleanly_when_readiness_or_read_is_interrupted() {
        let mut readiness_interrupted =
            ScriptedSessionSource::new(vec![Ok(sys::PollReadiness::Interrupted)], Vec::new());
        let mut read_interrupted = ScriptedSessionSource::new(
            vec![Ok(sys::PollReadiness::Ready)],
            vec![ScriptedSessionRead::Interrupted],
        );

        assert_eq!(
            SessionInput::new()
                .poll_with_source(&mut readiness_interrupted)
                .unwrap(),
            None
        );
        assert_eq!(readiness_interrupted.read_calls, 0);
        assert_eq!(
            SessionInput::new()
                .poll_with_source(&mut read_interrupted)
                .unwrap(),
            None
        );
        assert_eq!(read_interrupted.read_calls, 1);
    }

    #[test]
    fn session_poll_parses_bytes_from_injected_source() {
        let mut source = ScriptedSessionSource::new(
            vec![
                Ok(sys::PollReadiness::Ready),
                Ok(sys::PollReadiness::Timeout),
            ],
            vec![ScriptedSessionRead::Bytes(naws(80, 24))],
        );
        let mut input = SessionInput::new();

        assert_eq!(
            input.poll_with_source(&mut source).unwrap(),
            Some(SessionEvent::Resize(TerminalSize::new(80, 24)))
        );
        assert_eq!(source.read_calls, 1);
    }

    #[test]
    fn session_input_extracts_window_size_updates() {
        let mut input = SessionInput::new();

        assert_eq!(input.feed(b"random keystrokes"), None);
        assert_eq!(input.feed(&naws(80, 24)), Some(TerminalSize::new(80, 24)));

        // The last update in a chunk wins.
        let mut chunk = naws(100, 40);
        chunk.extend(naws(50, 20));
        assert_eq!(input.feed(&chunk), Some(TerminalSize::new(50, 20)));
    }

    #[test]
    fn session_input_applies_remote_viewport_limits() {
        let mut input = SessionInput::new();

        assert_eq!(
            input.feed(&naws(MAX_NAWS_WIDTH, 128)),
            Some(TerminalSize::new(MAX_NAWS_WIDTH, 128))
        );
        assert_eq!(input.feed(&naws(MAX_NAWS_WIDTH + 1, 1)), None);
        assert_eq!(input.feed(&naws(1, MAX_NAWS_HEIGHT + 1)), None);
        assert_eq!(input.feed(&naws(400, 200)), None);
        assert_eq!(input.feed(&naws(10_000, 10_000)), None);
    }

    #[test]
    fn session_input_handles_split_and_invalid_updates() {
        let mut input = SessionInput::new();

        // A NAWS sequence split across reads parses once complete.
        let bytes = naws(120, 40);
        let (head, tail) = bytes.split_at(4);
        assert_eq!(input.feed(head), None);
        assert_eq!(input.feed(tail), Some(TerminalSize::new(120, 40)));

        // Zero and out-of-bounds dimensions are rejected at the boundary.
        assert_eq!(input.feed(&naws(0, 24)), None);
        assert_eq!(input.feed(&naws(u16::MAX, 24)), None);

        // Non-NAWS subnegotiations are consumed but ignored.
        assert_eq!(
            input.feed(&[
                IAC,
                command(TelnetCommand::Sb),
                option(TelnetOption::TTYPE),
                0,
                b'v',
                b't',
                IAC,
                command(TelnetCommand::Se),
            ]),
            None
        );
    }

    fn poll_with_input(input: &mut SessionInput, bytes: Vec<u8>) -> Option<SessionEvent> {
        let mut source = ScriptedSessionSource::new(
            vec![
                Ok(sys::PollReadiness::Ready),
                Ok(sys::PollReadiness::Timeout),
            ],
            vec![ScriptedSessionRead::Bytes(bytes)],
        );
        input.poll_with_source(&mut source).unwrap()
    }

    #[test]
    fn session_poll_reports_quit_keys() {
        for bytes in [
            b"q".to_vec(),
            b"Q".to_vec(),
            vec![0x03],
            vec![IAC, command(TelnetCommand::Ip)],
            b"other keys first, then q".to_vec(),
        ] {
            assert_eq!(
                poll_with_input(&mut SessionInput::new(), bytes.clone()),
                Some(SessionEvent::Quit),
                "{bytes:?} did not end the session"
            );
        }
    }

    #[test]
    fn session_poll_ignores_keys_that_do_not_quit() {
        for bytes in [
            b"hello\r\n".to_vec(),
            b"\x1b[A".to_vec(),
            vec![0x04],
            vec![IAC, IAC],
            vec![IAC, command(TelnetCommand::Nop)],
            // Abort Output and Are You There are not requests to leave.
            vec![IAC, 245],
            vec![IAC, 246],
        ] {
            assert_eq!(
                poll_with_input(&mut SessionInput::new(), bytes.clone()),
                None,
                "{bytes:?} ended the session"
            );
        }
    }

    #[test]
    fn quit_byte_values_inside_telnet_commands_are_not_key_presses() {
        let mut input = SessionInput::new();

        // A terminal type that happens to contain the letter.
        let mut ttype = vec![
            IAC,
            command(TelnetCommand::Sb),
            option(TelnetOption::TTYPE),
            0,
        ];
        ttype.extend_from_slice(b"qansi");
        ttype.extend_from_slice(&[IAC, command(TelnetCommand::Se)]);
        assert_eq!(poll_with_input(&mut input, ttype), None);

        // Option numbers 113 ('q') and 3 (the Ctrl-C byte, and SGA).
        assert_eq!(
            poll_with_input(&mut input, vec![IAC, command(TelnetCommand::Will), b'q']),
            None
        );
        assert_eq!(
            poll_with_input(
                &mut input,
                option_command(TelnetCommand::Do, TelnetOption::SGA).to_vec()
            ),
            None
        );

        // A window 113 columns wide and 3 rows high is a resize, nothing more.
        assert_eq!(
            poll_with_input(&mut input, naws(u16::from(b'q'), 3)),
            Some(SessionEvent::Resize(TerminalSize::new(u16::from(b'q'), 3)))
        );
    }

    #[test]
    fn quit_wins_over_a_resize_and_stops_the_drain() {
        let mut bytes = naws(100, 40);
        bytes.push(b'q');
        let mut source = ScriptedSessionSource::new(
            vec![Ok(sys::PollReadiness::Ready), Ok(sys::PollReadiness::Ready)],
            vec![
                ScriptedSessionRead::Bytes(bytes),
                ScriptedSessionRead::Bytes(naws(50, 20)),
            ],
        );
        let mut input = SessionInput::new();

        assert_eq!(
            input.poll_with_source(&mut source).unwrap(),
            Some(SessionEvent::Quit)
        );
        assert_eq!(source.read_calls, 1);
    }

    #[test]
    fn quit_key_seen_during_negotiation_ends_the_session_at_its_first_poll() {
        // Once ahead of the handshake, where the negotiation loop parses it,
        // and once behind it, where it is handed over as read-ahead.
        let mut typed_early = b"q".to_vec();
        typed_early.extend(scripted_handshake(80, 24));
        let mut typed_late = scripted_handshake(80, 24);
        typed_late.push(b'q');

        for script in [typed_early, typed_late] {
            let mut input = ScriptedByteSource::new(script);
            let mut output = Vec::new();
            let mut session = negotiate_telnet_with_source(&mut output, &mut input).unwrap();
            let mut idle = ScriptedSessionSource::new(Vec::new(), Vec::new());

            assert_eq!(session.info.size, Some(TerminalSize::new(80, 24)));
            assert_eq!(
                session.input.poll_with_source(&mut idle).unwrap(),
                Some(SessionEvent::Quit)
            );
            assert_eq!(idle.read_calls, 0);
        }
    }

    struct Rng(u64);

    impl Rng {
        fn new(seed: u64) -> Self {
            Self(seed | 1)
        }

        fn next_u64(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }

        fn next_byte(&mut self) -> u8 {
            (self.next_u64() >> 24) as u8
        }

        fn below(&mut self, n: usize) -> usize {
            (self.next_u64() % n as u64) as usize
        }
    }

    // Adversarial coverage for the hand-rolled telnet parser. Until a nightly
    // cargo-fuzz target exists, this in-tree generator runs inside the normal
    // test gate. The parser must never panic, must keep the subnegotiation
    // buffer bounded, must parse deterministically, and negotiation over finite
    // input must always terminate.
    #[test]
    fn parser_survives_adversarial_input() {
        let mut seeds: Vec<Vec<u8>> = Vec::new();

        for byte in 0..=255u8 {
            seeds.push(vec![byte]);
            seeds.push(vec![IAC, byte]);
            seeds.push(vec![IAC, command(TelnetCommand::Sb), byte]);
        }

        seeds.push(vec![IAC; 4096]);

        let mut oversized = vec![
            IAC,
            command(TelnetCommand::Sb),
            option(TelnetOption::TTYPE),
            0,
        ];
        oversized.resize(oversized.len() + 8192, b'A');
        seeds.push(oversized);

        seeds.push(vec![
            IAC,
            command(TelnetCommand::Sb),
            option(TelnetOption::NAWS),
            0,
            80,
            IAC,
            command(TelnetCommand::Se),
        ]);

        let mut rng = Rng::new(0x9E37_79B9_7F4A_7C15);
        for _ in 0..5_000 {
            let len = rng.below(64);
            let mut bytes = Vec::with_capacity(len);
            for _ in 0..len {
                // Bias toward IAC so command/subnegotiation paths are exercised often.
                bytes.push(if rng.below(3) == 0 {
                    IAC
                } else {
                    rng.next_byte()
                });
            }
            seeds.push(bytes);
        }

        for bytes in &seeds {
            let mut parser = TelnetParser::new();
            for &byte in bytes {
                let _ = parser.push(byte);
                assert!(parser.sb.len() <= 1023, "subnegotiation buffer overflowed");
            }

            let mut input = ScriptedByteSource::new(bytes.clone());
            let mut output = Vec::new();
            negotiate_telnet_with_source(&mut output, &mut input).unwrap();

            assert_eq!(parser_events(bytes), parser_events(bytes));
        }
    }
}
