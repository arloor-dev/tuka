//! Private ABI between the Go I/O driver and the safe Rust library.
//! A handle belongs to one invocation and is never shared among threads.
//! Inputs are borrowed during a call, outputs until the next call or close.
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    ptr, slice, str,
};
use tuka_harness::{Engine, context::budget::Limits, message::RunId, state::Input};

pub struct Handle {
    engine: Engine,
    output: Vec<u8>,
    poisoned: bool,
}

#[repr(C)]
pub struct Buffer {
    data: *const u8,
    len: usize,
}

/// # Safety
/// `run` must point at `len` readable UTF-8 bytes for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tuka_engine_new(
    run: *const u8,
    len: usize,
    epoch: u64,
    limit: u64,
) -> *mut Handle {
    catch_unwind(|| {
        if run.is_null() || len == 0 {
            return None;
        }
        // SAFETY: the caller passes a non-empty borrowed Go string.
        let id = str::from_utf8(unsafe { slice::from_raw_parts(run, len) }).ok()?;
        let engine = Engine::new(RunId(id.to_owned()), epoch, 0, limit).ok()?;
        Some(Box::into_raw(Box::new(Handle {
            engine,
            output: Vec::new(),
            poisoned: false,
        })))
    })
    .ok()
    .flatten()
    .unwrap_or(ptr::null_mut())
}

/// # Safety
/// `handle` must be live and exclusively owned. `data` is readable for
/// `len` bytes. Copy the result before the next operation on this handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tuka_engine_step(
    handle: *mut Handle,
    effect: u64,
    attempt: u32,
    data: *const u8,
    len: usize,
) -> Buffer {
    let empty = Buffer {
        data: ptr::null(),
        len: 0,
    };
    if handle.is_null() || data.is_null() || len == 0 {
        return empty;
    }
    // SAFETY: handle and data obey the single-owner ABI above.
    let h = unsafe { &mut *handle };
    if h.poisoned {
        return empty;
    }
    let raw = unsafe { slice::from_raw_parts(data, len) };
    let result = catch_unwind(AssertUnwindSafe(|| {
        let mut ticket = h.engine.ticket().clone();
        ticket.effect = effect;
        ticket.attempt = attempt;
        let input: Input = serde_json::from_slice(raw).ok()?;
        let transition = h.engine.advance(&ticket, input);
        h.output.clear();
        match transition {
            Ok(t) => serde_json::to_writer(&mut h.output, &t).ok()?,
            Err(e) => serde_json::to_writer(&mut h.output, &e).ok()?,
        }
        Some(Buffer {
            data: h.output.as_ptr(),
            len: h.output.len(),
        })
    }));
    match result {
        Ok(Some(buf)) => buf,
        _ => {
            h.poisoned = true;
            empty
        }
    }
}

/// Per-chunk admission is read-only. Retry/reset still requires a transition.
///
/// # Safety
/// The optional handle must be live and owned by the calling segment.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tuka_engine_preview(
    handle: *const Handle,
    effect: u64,
    attempt: u32,
) -> bool {
    // SAFETY: no mutation or release is allowed during this call.
    let Some(h) = (unsafe { handle.as_ref() }) else {
        return false;
    };
    !h.poisoned && h.engine.accepts_preview(effect, attempt)
}

/// # Safety
/// The pointer must come from tuka_engine_new and be closed exactly once
/// after the last consumer copied its response.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tuka_engine_close(handle: *mut Handle) {
    if !handle.is_null() {
        // SAFETY: matching Box::into_raw in tuka_engine_new.
        drop(unsafe { Box::from_raw(handle) });
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn tuka_should_compact(measured: u64, threshold: u64) -> bool {
    Limits::default()
        .resolve(0, 0.0, threshold)
        .should_compact(measured)
}

/// Only opaque IDs and evidence flags cross this boundary. The host owns
/// durable history and must reconcile the correct session before calling.
///
/// # Safety
/// `data` must point at `len` readable bytes until this call returns.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tuka_recover_question(data: *const u8, len: usize) -> u8 {
    use tuka_harness::{
        checkpoint::{Evidence, Recovery},
        message::CallId,
    };
    if data.is_null() || len == 0 {
        return 0;
    }
    // SAFETY: the host supplies a nonempty serialized tuple for this call.
    let raw = unsafe { slice::from_raw_parts(data, len) };
    catch_unwind(|| {
        let Ok((call, answered, ev)) = serde_json::from_slice::<(CallId, bool, Evidence)>(raw)
        else {
            return 0;
        };
        match ev.recovery(&call, answered, true) {
            Recovery::AppendInput => 1,
            Recovery::ResumeInput => 2,
            Recovery::Completed => 3,
            Recovery::NeedsReview | Recovery::Wait | Recovery::Stopped => 0,
        }
    })
    .unwrap_or(0)
}

/// Stable signed representation for the Go host. Zero means unbounded
/// input, negative host sentinel values disable output/threshold overrides.
#[repr(C)]
pub struct ModelBudget {
    input: i64,
    output: i64,
    threshold: i64,
}

#[unsafe(no_mangle)]
pub extern "C" fn tuka_resolve_budget(
    context: i64,
    input: i64,
    output: i64,
    override_input: i64,
    requested: i64,
    ratio: f64,
    fallback: i64,
) -> ModelBudget {
    let limits = Limits {
        context: context.max(0) as u64,
        input: input.max(0) as u64,
        output: output.max(0) as u64,
        override_input: override_input.max(0) as u64,
    };
    let resolved = limits.resolve(requested.max(0) as u64, ratio, fallback.max(0) as u64);
    ModelBudget {
        input: resolved.input.unwrap_or(0) as i64,
        output: if requested < 0 {
            requested
        } else {
            resolved.output as i64
        },
        threshold: if fallback <= 0 {
            fallback
        } else {
            resolved.threshold.min(i64::MAX as u64) as i64
        },
    }
}

/// Return the legacy routing key, with its original prefix and field order.
/// No raw identifier leaves this operation or becomes a diagnostic.
///
/// # Safety
/// `input` and `output` must be disjoint and valid for `len` readable and
/// `capacity` writable bytes respectively for the duration of this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tuka_cache_key(
    input: *const u8,
    len: usize,
    output: *mut u8,
    capacity: usize,
) -> usize {
    use tuka_harness::context::cache::cache_key;
    if input.is_null() || output.is_null() || len == 0 {
        return 0;
    }
    // SAFETY: the caller provides a live nonempty buffer.
    let bytes = unsafe { slice::from_raw_parts(input, len) };
    catch_unwind(|| {
        let mut parts = str::from_utf8(bytes).ok()?.split('\0');
        let key = cache_key(
            parts.next()?,
            parts.next()?,
            parts.next()?,
            parts.next()?,
            parts.next()?,
        )
        .ok()?;
        if parts.next().is_some() || key.len() > capacity {
            return None;
        }
        // SAFETY: capacity was checked and the key has a fresh allocation.
        unsafe {
            ptr::copy_nonoverlapping(key.as_ptr(), output, key.len());
        }
        Some(key.len())
    })
    .ok()
    .flatten()
    .unwrap_or(0)
}

/// The caller keeps one byte per compaction domain. A rejected observation
/// does not change it or authorize an effect.
#[unsafe(no_mangle)]
pub extern "C" fn tuka_compaction_next(state: u8, signal: u8) -> u8 {
    use tuka_harness::context::compact::{Observation::*, Progress::*};
    let current = match state {
        0 => Ready,
        1 => Summarizing,
        2 => Writing,
        3 => Recorded,
        4 => Suppressed,
        _ => return u8::MAX,
    };
    let obs = match signal {
        1 => AboveThreshold,
        2 => BelowThreshold,
        3 => NoWindow,
        4 => Validated,
        5 => Committed,
        6 => Discarded,
        _ => return u8::MAX,
    };
    current.next(obs).map_or(u8::MAX, |next| next as u8)
}

/// # Safety
/// The host lends immutable event identities, never content, for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tuka_window_matches(data: *const u8, len: usize) -> bool {
    use tuka_harness::context::compact::{StoredRef, unchanged_window};
    if data.is_null() || len == 0 {
        return false;
    }
    // SAFETY: the non-empty input buffer is borrowed from the host.
    let raw = unsafe { slice::from_raw_parts(data, len) };
    catch_unwind(|| {
        type Proof = (Vec<StoredRef>, Vec<StoredRef>, i64, i64, bool);
        let Ok((before, current, start, end, idle)) = serde_json::from_slice::<Proof>(raw) else {
            return false;
        };
        unchanged_window(&before, &current, start, end, idle)
    })
    .unwrap_or(false)
}

/// Sparse positions and request-local ordinals. Matches native.HistoryPart.
/// 1 = call, 2 = result, 3 = placeholder. Flags and source are outputs.
#[repr(C)]
pub struct HistoryPart {
    message: u32,
    part: u32,
    width: u32,
    id: u32,
    name: u32,
    kind: u32,
    flags: u32,
    source: u32,
}

/// # Safety
/// The driver exclusively lends `len` initialized, aligned entries for the
/// duration of this call. No pointer or user content is retained.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tuka_history_align(
    data: *mut HistoryPart,
    len: usize,
    signed: bool,
) -> i32 {
    use tuka_harness::message::history::{Kind, Receipt, Token, align};
    if data.is_null()
        || len == 0
        || len > u32::MAX as usize
        || len > isize::MAX as usize / size_of::<HistoryPart>()
    {
        return -1;
    }
    catch_unwind(|| {
        // SAFETY: non-null, size checked above, exclusive caller-owned span.
        let entries = unsafe { slice::from_raw_parts_mut(data, len) };
        let mut tokens = Vec::with_capacity(len);
        for item in entries.iter() {
            if item.id == 0 || item.part >= item.width {
                return -1;
            }
            let kind = match item.kind {
                1 => Kind::Call,
                2 => Kind::Result { aborted: false },
                3 => Kind::Result { aborted: true },
                _ => return -1,
            };
            tokens.push(Token {
                message: item.message as usize,
                part: item.part as usize,
                width: item.width as usize,
                id: item.id,
                name: item.name,
                kind,
            });
        }
        let mut dirty = false;
        for (row, edit) in entries.iter_mut().zip(align(&tokens, signed)) {
            row.flags = u32::from(edit.remove)
                | (u32::from(edit.recover) << 1)
                | (u32::from(edit.append.is_some()) << 2);
            row.source = match edit.append {
                Some(Receipt::From(index)) => index as u32 + 1,
                _ => 0,
            };
            dirty |= row.flags != 0;
        }
        i32::from(dirty)
    })
    .unwrap_or(-1)
}
