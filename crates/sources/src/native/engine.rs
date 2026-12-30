//! Only this file depends on wasmi. An execution owns its Store and its two messages.
use super::{Fault, Result, Services, wire::MESSAGE};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::time::Instant;
use wasmi::{
    Caller, CompilationMode, Config, EnforcedLimits, Engine, Error, Linker, Memory, Module, Store,
    StoreLimits, StoreLimitsBuilder, TypedResumableCall, Val,
};

const ABI: &str = "lavalink:plugin/1";
const SLICE: u64 = 100_000;
const INSTANTIATE: u64 = 1_000_000;
const BUDGET: u64 = 200_000_000;
pub(super) const FILE: usize = 2 << 20;

pub(super) struct Program {
    engine: Engine,
    module: Module,
    linker: Linker<State>,
}

struct State {
    services: Option<Arc<Services>>,
    limits: StoreLimits,
    input: Vec<u8>,
    output: Option<Vec<u8>>,
    pending: bool,
    requests: u8,
    logs: u8,
    operations: u16,
    copied: usize,
    since: Instant,
}

fn stop() -> Error {
    Error::new("Plugin interrupted")
}

impl State {
    fn charge(&mut self, len: usize) -> std::result::Result<(), Error> {
        self.operations = self.operations.checked_sub(1).ok_or_else(stop)?;
        self.copied = self.copied.checked_sub(len).ok_or_else(stop)?;
        Ok(())
    }
}

fn memory(c: &Caller<'_, State>) -> std::result::Result<Memory, Error> {
    c.get_export("memory")
        .and_then(|e| e.into_memory())
        .ok_or_else(stop)
}

fn take(mut c: Caller<'_, State>, ptr: u32, capacity: u32) -> std::result::Result<i32, Error> {
    let len = c.data().input.len();
    if capacity == 0 {
        c.data_mut().charge(0)?;
        return Ok(len as i32);
    }
    if (capacity as usize) < len {
        return Err(stop());
    }
    c.data_mut().charge(len)?;
    let input = std::mem::take(&mut c.data_mut().input);
    memory(&c)?
        .write(&mut c, ptr as usize, &input)
        .map_err(|_| stop())?;
    Ok(len as i32)
}

fn give(mut c: Caller<'_, State>, ptr: u32, len: u32) -> std::result::Result<i32, Error> {
    let len = len as usize;
    if len == 0 || len > MESSAGE || c.data().output.is_some() {
        return Err(stop());
    }
    c.data_mut().charge(len)?;
    let mut output = vec![0; len];
    memory(&c)?
        .read(&c, ptr as usize, &mut output)
        .map_err(|_| stop())?;
    c.data_mut().output = Some(output);
    Ok(0)
}

fn http(mut c: Caller<'_, State>) -> std::result::Result<i32, Error> {
    let state = c.data_mut();
    if state.services.is_none() || state.output.is_none() || state.requests >= 12 {
        return Err(stop());
    }
    state.requests += 1;
    state.pending = true;
    // The only trap resumed is this request. No Wasm borrow spans the wait.
    Err(stop())
}

fn config(mut c: Caller<'_, State>) -> std::result::Result<i32, Error> {
    let state = c.data_mut();
    state.charge(0)?;
    state.input = state.services.as_ref().ok_or_else(stop)?.config.clone();
    Ok(0)
}

fn cache(mut c: Caller<'_, State>) -> std::result::Result<i32, Error> {
    let state = c.data_mut();
    state.charge(0)?;
    let bytes = state.output.take().ok_or_else(stop)?;
    state.input = state
        .services
        .as_ref()
        .ok_or_else(stop)?
        .cache(&bytes)
        .map_err(|_| stop())?;
    Ok(0)
}

fn log(mut c: Caller<'_, State>) -> std::result::Result<(), Error> {
    let state = c.data_mut();
    let bytes = state.output.take().ok_or_else(stop)?;
    if bytes.len() > 256 || state.logs >= 8 {
        return Err(stop());
    }
    state.logs += 1;
    let name = &state
        .services
        .as_ref()
        .ok_or_else(stop)?
        .manifest
        .plugin_name;
    let text = std::str::from_utf8(&bytes).map_err(|_| stop())?;
    tracing::info!(target: super::LOGGER, "[{name}] {}", text.escape_debug());
    Ok(())
}

fn epoch() -> Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}

fn clock(mut c: Caller<'_, State>) -> std::result::Result<i64, Error> {
    c.data_mut().charge(0)?;
    Ok(epoch().as_millis() as i64)
}

fn random(mut c: Caller<'_, State>) -> std::result::Result<i64, Error> {
    c.data_mut().charge(0)?;
    Ok(rand::random())
}

fn wasi_clock(
    mut c: Caller<'_, State>,
    id: i32,
    _: i64,
    ptr: u32,
) -> std::result::Result<i32, Error> {
    c.data_mut().charge(8)?;
    let stamp = match id {
        0 => epoch(),
        1 => c.data().since.elapsed(),
        _ => return Err(stop()),
    };
    let bytes = (stamp.as_nanos() as u64).to_le_bytes();
    memory(&c)?
        .write(&mut c, ptr as usize, &bytes)
        .map_err(|_| stop())?;
    Ok(0)
}

fn wasi_random(mut c: Caller<'_, State>, ptr: u32, len: u32) -> std::result::Result<i32, Error> {
    if len > 4096 {
        return Err(stop());
    }
    c.data_mut().charge(len as usize)?;
    let mut buf = vec![0; len as usize];
    rand::fill(buf.as_mut_slice());
    memory(&c)?
        .write(&mut c, ptr as usize, &buf)
        .map_err(|_| stop())?;
    Ok(0)
}

impl Program {
    pub(super) fn new(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > FILE {
            return Err(Fault);
        }
        let mut cfg = Config::default();
        cfg.consume_fuel(true)
            .compilation_mode(CompilationMode::LazyTranslation)
            .enforced_limits(EnforcedLimits::strict())
            .set_max_recursion_depth(256)
            .set_min_stack_height(1024)
            .set_max_stack_height(512 << 10);
        let engine = Engine::new(&cfg);
        let module = Module::new(&engine, bytes).map_err(|_| Fault)?;
        for name in ["describe", "load", "open"] {
            let ty = module.get_export(name).ok_or(Fault)?;
            let signature = ty.func().ok_or(Fault)?;
            if !signature.params().is_empty() || !signature.results().is_empty() {
                return Err(Fault);
            }
        }
        if module
            .get_export("memory")
            .is_none_or(|t| t.memory().is_none())
        {
            return Err(Fault);
        }
        let mut linker = Linker::<State>::new(&engine);
        linker.func_wrap(ABI, "take", take).map_err(|_| Fault)?;
        linker.func_wrap(ABI, "give", give).map_err(|_| Fault)?;
        linker.func_wrap(ABI, "http", http).map_err(|_| Fault)?;
        linker.func_wrap(ABI, "config", config).map_err(|_| Fault)?;
        linker.func_wrap(ABI, "cache", cache).map_err(|_| Fault)?;
        linker.func_wrap(ABI, "log", log).map_err(|_| Fault)?;
        linker.func_wrap(ABI, "clock", clock).map_err(|_| Fault)?;
        linker.func_wrap(ABI, "random", random).map_err(|_| Fault)?;
        for (i, import) in module.imports().enumerate() {
            if i >= 64 {
                return Err(Fault);
            }
            let ns = import.module();
            if ns == ABI {
                continue;
            }
            if !matches!(ns, "wasi_snapshot_preview1" | "wasi_unstable") {
                return Err(Fault);
            }
            let ty = import.ty().func().ok_or(Fault)?.clone();
            match import.name() {
                "clock_time_get" => linker.func_wrap(ns, import.name(), wasi_clock),
                "random_get" => linker.func_wrap(ns, import.name(), wasi_random),
                _ => linker.func_new(ns, import.name(), ty, |_, _, _| Err(stop())),
            }
            .map_err(|_| Fault)?;
        }
        Ok(Self {
            engine,
            module,
            linker,
        })
    }

    pub(super) async fn call(
        &self,
        services: Option<Arc<Services>>,
        op: &str,
        input: Vec<u8>,
        deadline: Instant,
    ) -> Result<Vec<u8>> {
        if input.len() > MESSAGE {
            return Err(Fault);
        }
        let state = State {
            services,
            // trap_on_grow_failure also interrupts growths that are waiting for fuel.
            limits: StoreLimitsBuilder::new()
                .memory_size(16 << 20)
                .table_elements(4096)
                .tables(1)
                .memories(1)
                .instances(1)
                .build(),
            input,
            output: None,
            requests: 0,
            pending: false,
            logs: 0,
            operations: 128,
            copied: 8 << 20,
            since: Instant::now(),
        };
        let mut store = Store::new(&self.engine, state);
        store.limiter(|s| &mut s.limits);
        // The copy of the segments and the start function are not resumable.
        store.set_fuel(INSTANTIATE).map_err(|_| Fault)?;
        let instance = self
            .linker
            .instantiate_and_start(&mut store, &self.module)
            .map_err(|_| Fault)?;
        let startup = INSTANTIATE - store.get_fuel().map_err(|_| Fault)?;
        if startup >= SLICE {
            tokio::task::yield_now().await;
        }
        if store.data().output.is_some() || Instant::now() >= deadline {
            return Err(Fault);
        }
        let mut remaining = BUDGET - startup - SLICE;
        store.set_fuel(SLICE).map_err(|_| Fault)?;
        let func = instance
            .get_typed_func::<(), ()>(&store, op)
            .map_err(|_| Fault)?;
        let mut call = func.call_resumable(&mut store, ()).map_err(|_| Fault)?;
        loop {
            if Instant::now() >= deadline {
                return Err(Fault);
            }
            call = match call {
                TypedResumableCall::Finished(()) => {
                    return store.data_mut().output.take().ok_or(Fault);
                }
                TypedResumableCall::OutOfFuel(pause) => {
                    let fuel = SLICE.max(pause.required_fuel());
                    // An indivisible instruction must not monopolize a thread.
                    if fuel > 1_000_000 {
                        return Err(Fault);
                    }
                    remaining = remaining.checked_sub(fuel).ok_or(Fault)?;
                    tokio::task::yield_now().await;
                    store.set_fuel(fuel).map_err(|_| Fault)?;
                    pause.resume(&mut store)
                }
                TypedResumableCall::HostTrap(pause) => {
                    let state = store.data_mut();
                    if !std::mem::take(&mut state.pending) {
                        return Err(Fault);
                    }
                    let message = state.output.take().ok_or(Fault)?;
                    let (status, body) = state
                        .services
                        .as_ref()
                        .ok_or(Fault)?
                        .http(&message, deadline)
                        .await?;
                    state.input = body;
                    pause.resume(&mut store, &[Val::I32(status)])
                }
            }
            .map_err(|_| Fault)?;
        }
    }
}
