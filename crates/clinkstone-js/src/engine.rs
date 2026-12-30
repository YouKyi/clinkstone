use crate::process::{LIMIT, MAX_OUTPUT};
use rquickjs::{Context, Runtime};
use std::{
    thread::sleep,
    time::{Duration, Instant},
};

// Highest measured on a real player: 236 MiB for the whole process.
const MEMORY: usize = 384 << 20;
// The main thread usually has 8 MiB. Deep recursion must end as a script error.
const STACK: usize = 4 << 20;
const WORK: Duration = Duration::from_millis(4);
const REST: Duration = Duration::from_millis(2);

pub fn run(program: &str, input: String, shared: bool) -> Option<String> {
    let runtime = Runtime::new().ok()?;
    runtime.set_memory_limit(MEMORY);
    runtime.set_max_stack_size(STACK);
    let start = Instant::now();
    let mut slice = start;
    runtime.set_interrupt_handler(Some(Box::new(move || {
        // Low priority is not enough under a quota: the child would spend the whole server's.
        if shared && slice.elapsed() >= WORK {
            sleep(REST);
            slice = Instant::now();
        }
        start.elapsed() > LIMIT
    })));
    let context = Context::full(&runtime).ok()?;
    context.with(|ctx| {
        ctx.globals().set("input", input).ok()?;
        let result: rquickjs::String = ctx.eval(program).ok()?;
        result.to_string().ok().filter(|s| s.len() <= MAX_OUTPUT)
    })
}
