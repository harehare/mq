#![no_main]

use libfuzzer_sys::fuzz_target;
use mq_fuzz::HtmlInput;

fuzz_target!(|input: HtmlInput| {
    mq_fuzz::convert_html(&input);
});
