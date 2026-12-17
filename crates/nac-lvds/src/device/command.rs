//! The driver's ioctls the firmware uses, each listed once: its number and how its argument
//! is passed.
//!
//! Many of the numbers don't say how the argument is passed: values passed directly under
//! `_IOW` numbers, results written back under `_IOW` numbers, a 3600-byte copy under a 4-byte
//! number. [`Argument`] says what the driver really does.

use nac_cuse::{self as cuse, Area, errno};

/// How an ioctl's argument is passed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Argument {
    /// The value itself, or nothing.
    Value,
    /// The caller's memory at the argument: `input` bytes read, `output` bytes written back.
    Memory { input: usize, output: usize },
}

impl Argument {
    /// The answer that gets the argument's data at hand, if the request lacks it: a refusal
    /// for no memory at all (as the driver refuses a null pointer), or a request to send the
    /// ioctl again with the caller's memory copied in and room for what is written back.
    pub fn staging(self, unique: u64, arg: u64, input: &[u8], output_size: u32) -> Option<Vec<u8>> {
        let Argument::Memory { input: wanted, output } = self else { return None };
        if arg == 0 {
            return Some(cuse::error_reply(unique, errno::EINVAL));
        }
        if input.len() >= wanted && output_size as usize >= output {
            return None;
        }
        let area = |size: usize| Area { address: arg, size: size as u64 };
        let input = if wanted > 0 { vec![area(wanted)] } else { Vec::new() };
        let output = if output > 0 { vec![area(output)] } else { Vec::new() };
        Some(cuse::ioctl_retry(unique, &input, &output))
    }
}

const fn reads(size: usize) -> Argument {
    Argument::Memory { input: size, output: 0 }
}

const fn writes(size: usize) -> Argument {
    Argument::Memory { input: 0, output: size }
}

/// The driver's error array: 150 entries of 24 bytes.
pub const ERROR_ARRAY_SIZE: usize = 3600;
/// One entry of the driver's trace ring.
pub const TRACE_ENTRY_SIZE: usize = 24;
/// The trace filters the driver holds at most.
pub const TRACE_FILTERS: usize = 6;

/// Defines [`Command`] from a table of name, number and argument.
macro_rules! commands {
    ($($name:ident = $number:literal, $argument:expr;)*) => {
        /// An ioctl the firmware uses, by the driver's number.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        #[repr(u32)]
        pub enum Command {
            $($name = $number,)*
        }

        impl Command {
            /// Every command.
            pub const ALL: &[Command] = &[$(Command::$name,)*];

            /// How the command's argument is passed.
            pub fn argument(self) -> Argument {
                match self {
                    $(Command::$name => $argument,)*
                }
            }
        }
    };
}

commands! {
    // Settings for the display.
    SetBrightness = 0x4001_7400, Argument::Value;
    SetDisplayMode = 0x4004_7401, Argument::Value;
    SetLifecyclePhase = 0x4001_7404, Argument::Value;
    ClearDefects = 0x4001_7405, Argument::Value;
    StoreDefects = 0x4001_7406, Argument::Value;
    SetComOff = 0x4001_7407, Argument::Value;
    SetSupply = 0x4004_740f, Argument::Value;
    SetMuxSupervision = 0x4001_7410, Argument::Value;
    SetDisplayPower = 0x4004_7415, Argument::Value;
    SetEmiCalibration = 0x4004_74bf, reads(5);
    PrbsTest = 0x4004_74b8, Argument::Memory { input: 8, output: 8 };
    // The display's state.
    GetVideoTimingDefect = 0x4004_7412, writes(1);
    GetInfoTactileDefect = 0x4004_7413, writes(1);
    GetInfoTactileState = 0x8004_74af, writes(1);
    // Supervision.
    SetMessageSupervision = 0x4001_7416, Argument::Value;
    StopMessageSupervision = 0x4004_7417, writes(1);
    GetMissingSlave = 0x4004_7418, writes(1);
    StartLineFaultCheck = 0x7419, Argument::Value;
    StopLineFaultCheck = 0x4004_741a, writes(4);
    GetLineFaults1 = 0x4004_741b, writes(4);
    GetLineFaults2 = 0x4004_74c4, writes(4);
    SetLineFaults1 = 0x4004_74ad, reads(4);
    SetLineFaults2 = 0x4004_74c5, reads(4);
    GetLineFaultBlocked = 0x8004_74c2, writes(4);
    GetAbsentCount = 0x8004_74ab, writes(4);
    SetAbsentCount = 0x4004_74ac, reads(4);
    WaitDisplayState = 0x4004_742c, writes(4);
    WaitMissingSlave = 0x4004_742e, writes(4);
    WaitLineFault = 0x8004_74ae, writes(4);
    // The driver itself.
    GetDriverAlive = 0x8004_74b4, writes(1);
    SetDriverAlive = 0x4004_74b5, reads(1);
    GetLifecycleState = 0x8004_74c1, writes(4);
    GetSlotIndex = 0x8004_74b1, writes(4);
    GetNetworkLinked = 0x8004_74aa, writes(4);
    GetFirstConnection = 0x8004_74c3, writes(4);
    GetGatewayState = 0x8004_742f, writes(4);
    GetSchedulerState = 0x8004_7432, writes(4);
    GetProduct = 0x8004_740b, writes(4);
    // Tracing.
    ReadTrace = 0x8004_74a4, writes(TRACE_ENTRY_SIZE);
    GetErrorArray = 0x8004_74a0, writes(ERROR_ARRAY_SIZE);
    AddTraceFilter = 0x4004_74a2, reads(4);
    RemoveTraceFilter = 0x4004_74b3, reads(4);
    GetTraceFilters = 0x8004_74b2, writes(4 * TRACE_FILTERS);
}

impl Command {
    /// The command of the driver's number `number`, if the device knows it.
    pub fn from_number(number: u32) -> Option<Self> {
        Self::ALL.iter().copied().find(|&command| u32::from(command) == number)
    }
}

impl From<Command> for u32 {
    fn from(command: Command) -> u32 {
        command as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_name_their_commands() {
        for &command in Command::ALL {
            assert_eq!(Command::from_number(command.into()), Some(command));
        }
        assert_eq!(Command::from_number(0x8004_74bc), None);
        assert_eq!(Command::GetErrorArray.argument(), writes(3600), "despite its number");
    }
}
