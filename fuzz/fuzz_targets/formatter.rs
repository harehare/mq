#![no_main]

use libfuzzer_sys::fuzz_target;
use mq_fuzz::FormatInput;

fuzz_target!(|input: FormatInput| {
    mq_fuzz::check_format(&input);
});
