//! Rune engine: compiles scripts and calls their functions with JSON values.

mod convert;
pub mod host;
mod modules;
mod time;

use std::sync::Arc;

use rune::runtime::{RuntimeContext, Unit};
use rune::{Context, Diagnostics, Source, Sources, Vm};
use serde_json::Value as Json;

/// VM instructions per call; stops endless loops that never call a host function.
const INSTRUCTION_BUDGET: usize = if cfg!(test) { 1_000_000 } else { 100_000_000 };

/// Language runtime with the host modules, shared by all extensions.
pub struct Engine {
    context: Context,
    runtime: Arc<RuntimeContext>,
}

/// A compiled script with its source, which error messages quote.
#[derive(Clone)]
pub struct Compiled {
    unit: Arc<Unit>,
    sources: Arc<Sources>,
}

impl Engine {
    pub fn new() -> Result<Self, String> {
        let build = || -> Result<Self, rune::support::Error> {
            let mut context = Context::with_default_modules()?;
            modules::install(&mut context)?;
            let runtime = Arc::new(context.runtime()?);
            Ok(Self { context, runtime })
        };
        build().map_err(|e| e.to_string())
    }

    /// Compiles a script. The error contains the compiler's messages.
    pub fn compile(&self, name: &str, text: &str) -> Result<Compiled, String> {
        let mut sources = Sources::new();
        let source = Source::new(name, text).map_err(|e| e.to_string())?;
        sources.insert(source).map_err(|e| e.to_string())?;
        let mut diagnostics = Diagnostics::new();
        let result = rune::prepare(&mut sources)
            .with_context(&self.context)
            .with_diagnostics(&mut diagnostics)
            .build();
        match result {
            Ok(unit) => Ok(Compiled {
                unit: Arc::new(unit),
                sources: Arc::new(sources),
            }),
            Err(_) => Err(render(|out| diagnostics.emit(out, &sources).is_ok())
                .unwrap_or_else(|| "compilation failed".into())),
        }
    }

    pub fn has_function(&self, script: &Compiled, name: &str) -> bool {
        Vm::new(self.runtime.clone(), script.unit.clone())
            .lookup_function([name])
            .is_ok()
    }

    /// Calls a script function and returns its result; `Ok(..)` is unwrapped and `Err(..)`
    /// becomes an error. Blocks the thread. Host functions need [`host::with_installed`].
    pub fn call(&self, script: &Compiled, name: &str, arg: Option<Json>) -> Result<Json, String> {
        let mut vm = Vm::new(self.runtime.clone(), script.unit.clone());
        let arg = arg.map(convert::json_to_rune).transpose()?;
        let result = rune::runtime::budget::with(INSTRUCTION_BUDGET, || match arg {
            Some(arg) => vm.call([name], (arg,)),
            None => vm.call([name], ()),
        })
        .call();
        let value = result.map_err(|e| {
            render(|out| e.emit(out, &script.sources).is_ok())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| e.to_string())
        })?;
        let value = convert::unwrap_result(value)?;
        convert::rune_to_json(&value).map_err(|e| format!("`{name}` returned {e}"))
    }
}

/// Collects diagnostics as plain text.
fn render(emit: impl FnOnce(&mut rune::termcolor::NoColor<Vec<u8>>) -> bool) -> Option<String> {
    let mut out = rune::termcolor::NoColor::new(Vec::new());
    emit(&mut out).then(|| {
        String::from_utf8_lossy(&out.into_inner())
            .trim_end()
            .to_owned()
    })
}
