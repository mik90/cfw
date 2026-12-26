//! Shared C++ callback support: framework-owned types exposed to callback bridges.
//!
//! Callback bridge crates alias [`ffi::Context`] and [`ffi::MessageHeader`] from
//! their own cxx bridge:
//!
//! ```ignore
//! include!("callback_cxx/src/lib.rs.h");
//! type Context = ::callback_cxx::ffi::Context;
//! type MessageHeader = ::callback_cxx::ffi::MessageHeader;
//! ```
//!
//! The whole crate is gated behind the `cxx` feature so default workspace
//! builds need no C++ toolchain.
#![cfg(feature = "cxx")]

use std::pin::Pin;

use callback::{
    CallbackNameInterner as CallbackNameInternerImpl,
    ChannelNameInterner as ChannelNameInternerImpl,
};

mod output;
pub use output::{OutputUninit, SpanEntryOutcome, SpanEntryStatus, SpanHandle};

/// Borrowed C++ view of the callback-name table.
///
/// cxx needs a local type to bridge. This transparent wrapper has the same
/// layout as the framework interner and is only ever borrowed from [`context`].
#[repr(transparent)]
pub struct CallbackNameInterner(CallbackNameInternerImpl);

/// Borrowed C++ view of the channel-name table.
///
/// cxx needs a local type to bridge. This transparent wrapper has the same
/// layout as the framework interner and is only ever borrowed from [`context`].
#[repr(transparent)]
pub struct ChannelNameInterner(ChannelNameInternerImpl);

impl CallbackNameInterner {
    /// Number of interned callback names.
    pub fn count(&self) -> usize {
        self.0.len()
    }

    /// Looks up a callback name by its interned index.
    pub fn name(&self, id: u32) -> ffi::NameLookup<'_> {
        match callback::string_interner::CallbackId::from_index(id as usize)
            .and_then(|id| self.0.try_lookup_by_id(id))
        {
            Some(name) => ffi::NameLookup { found: true, name },
            None => ffi::NameLookup {
                found: false,
                name: "",
            },
        }
    }

    /// Looks up the interned index for a callback name.
    pub fn id(&self, name: &str) -> ffi::IdLookup {
        match self.0.lookup_by_value(name) {
            Some(id) => ffi::IdLookup {
                found: true,
                id: id.index() as u32,
            },
            None => ffi::IdLookup {
                found: false,
                id: 0,
            },
        }
    }
}

impl ChannelNameInterner {
    /// Number of interned channel names.
    pub fn count(&self) -> usize {
        self.0.len()
    }

    /// Looks up a channel name by its interned index.
    pub fn name(&self, id: u32) -> ffi::NameLookup<'_> {
        match callback::string_interner::ChannelId::from_index(id as usize)
            .and_then(|id| self.0.try_lookup_by_id(id))
        {
            Some(name) => ffi::NameLookup { found: true, name },
            None => ffi::NameLookup {
                found: false,
                name: "",
            },
        }
    }

    /// Looks up the interned index for a channel name.
    pub fn id(&self, name: &str) -> ffi::IdLookup {
        match self.0.lookup_by_value(name) {
            Some(id) => ffi::IdLookup {
                found: true,
                id: id.index() as u32,
            },
            None => ffi::IdLookup {
                found: false,
                id: 0,
            },
        }
    }
}

/// Mirror of the pure C++ `cfw::ChannelNameTable` stored in [`ffi::Context`].
///
/// The C++ struct adds `std::optional` lookup methods; only the pointer field
/// crosses the FFI boundary.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ChannelNameTable {
    interner: *const ChannelNameInterner,
}

// SAFETY: `ChannelNameTable` is `#[repr(C)]` with a single pointer field,
// matching the trivial C++ struct declared in `names_decl.hpp`.
unsafe impl cxx::ExternType for ChannelNameTable {
    type Id = cxx::type_id!("cfw::ChannelNameTable");
    type Kind = cxx::kind::Trivial;
}

/// Mirror of the pure C++ `cfw::CallbackNameTable` stored in [`ffi::Context`].
///
/// The C++ struct adds `std::optional` lookup methods; only the pointer field
/// crosses the FFI boundary.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct CallbackNameTable {
    interner: *const CallbackNameInterner,
}

// SAFETY: `CallbackNameTable` is `#[repr(C)]` with a single pointer field,
// matching the trivial C++ struct declared in `names_decl.hpp`.
unsafe impl cxx::ExternType for CallbackNameTable {
    type Id = cxx::type_id!("cfw::CallbackNameTable");
    type Kind = cxx::kind::Trivial;
}

/// Mirror of the pure C++ `cfw::Context` view.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Context {
    pub now_nanos: i64,
    pub channel_names: ChannelNameTable,
    pub callback_names: CallbackNameTable,
    callback_name_data: *const u8,
    callback_name_len: usize,
    callback_id_value: u32,
    stop_context: *const u8,
}

// SAFETY: `Context` is `#[repr(C)]` and matches the trivially copyable C++
// struct declared in `context_decl.hpp`.
unsafe impl cxx::ExternType for Context {
    type Id = cxx::type_id!("cfw::Context");
    type Kind = cxx::kind::Trivial;
}

#[cxx::bridge(namespace = "cfw")]
pub mod ffi {
    /// Result of looking up an interned name by its index.
    ///
    /// `name` is a borrowed view into the interner, so C++ receives a
    /// `rust::Str` without copying or allocating. It is only valid while the
    /// interner table is alive.
    #[derive(Clone, Copy, Debug, Default)]
    pub struct NameLookup<'a> {
        pub found: bool,
        pub name: &'a str,
    }

    /// Result of looking up an interned name's index by value.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct IdLookup {
        pub found: bool,
        pub id: u32,
    }

    /// Metadata attached to every message as it passes through the pub/sub system.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct MessageHeader {
        /// Publication time in nanoseconds.
        published_at: i64,
        /// Declaration-order index within the channel's publisher storage.
        publisher_index: u32,
        /// Send-order index within this publisher's committed batch.
        batch_index: u32,
    }

    unsafe extern "C++" {
        include!("callback_cxx/src/names_decl.hpp");
        include!("callback_cxx/src/context_decl.hpp");

        type ChannelNameTable = crate::ChannelNameTable;
        type CallbackNameTable = crate::CallbackNameTable;
        type Context = crate::Context;
    }

    extern "Rust" {
        type CallbackNameInterner;
        type ChannelNameInterner;

        fn count(self: &CallbackNameInterner) -> usize;
        unsafe fn name<'a>(self: &'a CallbackNameInterner, id: u32) -> NameLookup<'a>;
        fn id(self: &CallbackNameInterner, name: &str) -> IdLookup;

        fn count(self: &ChannelNameInterner) -> usize;
        unsafe fn name<'a>(self: &'a ChannelNameInterner, id: u32) -> NameLookup<'a>;
        fn id(self: &ChannelNameInterner, name: &str) -> IdLookup;

        /// Ask the executor running this callback to stop. The current callback
        /// finishes normally; no new work is scheduled afterwards.
        fn request_stop(context: &Context);
    }
}

/// Ask the executor running this callback to stop. The current callback
/// finishes normally; no new work is scheduled afterwards.
pub fn request_stop(context: &Context) {
    if context.stop_context.is_null() {
        return;
    }
    // SAFETY: `context()` points this field at the live callback context for
    // the current invocation, and the C++ view never outlives that call.
    unsafe { &*context.stop_context.cast::<callback::Context<'static>>() }.request_stop();
}

impl Context {
    /// Interned ID of the running callback in `callback_names`.
    pub fn callback_id(&self) -> u32 {
        self.callback_id_value
    }
    /// Ask the executor running this callback to stop.
    pub fn request_stop(&self) {
        request_stop(self);
    }
}

/// Convert the executor context into its C++ view.
pub fn context(context: &callback::Context<'_>) -> Context {
    // `CallbackNameInterner` and `ChannelNameInterner` are
    // `#[repr(transparent)]` wrappers over the interners borrowed from
    // `context`, so these pointers are valid for the returned view.
    let channel_names = ChannelNameTable {
        interner: context.channel_names() as *const ChannelNameInternerImpl
            as *const ChannelNameInterner,
    };
    let callback_names = CallbackNameTable {
        interner: context.callback_names() as *const CallbackNameInternerImpl
            as *const CallbackNameInterner,
    };

    let callback_name = context.callback_name().as_str();
    Context {
        now_nanos: context.now().to_nanoseconds(),
        channel_names,
        callback_names,
        callback_name_data: callback_name.as_ptr(),
        callback_name_len: callback_name.len(),
        callback_id_value: context.callback_id().index() as u32,
        stop_context: context as *const callback::Context<'_> as *const u8,
    }
}

/// Convert a message header into its C++ view.
pub fn message_header(header: &callback::message::MessageHeader) -> ffi::MessageHeader {
    ffi::MessageHeader {
        published_at: header.published_at.to_nanoseconds(),
        publisher_index: header.publisher_index,
        batch_index: header.batch_index,
    }
}

/// Exclusive ownership of a C++ callback object.
///
/// Executors move callbacks between worker threads but invoke a callback from
/// one thread at a time; a callback implementation must not be shared concurrently.
pub struct SendCallback<T: cxx::memory::UniquePtrTarget>(cxx::UniquePtr<T>);

impl<T: cxx::memory::UniquePtrTarget> SendCallback<T> {
    pub fn new(callback: cxx::UniquePtr<T>) -> Self {
        Self(callback)
    }

    pub fn pin_mut(&mut self) -> Pin<&mut T> {
        self.0.pin_mut()
    }
}

// SAFETY: see the type-level contract above; `T` is an opaque C++ type whose
// thread-safety cannot be expressed on the Rust side.
unsafe impl<T: cxx::memory::UniquePtrTarget> Send for SendCallback<T> {}

#[cfg(test)]
mod tests {
    use callback::executor::ExecutorStopSignal;
    use callback::time::FrameworkTime;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    struct RecordingStopSignal(Arc<AtomicBool>);

    impl ExecutorStopSignal for RecordingStopSignal {
        fn request_stop(&self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[test]
    fn context_request_stop_delegates_to_executor_signal() {
        let stopped = Arc::new(AtomicBool::new(false));
        let stop = RecordingStopSignal(stopped.clone());
        let channels = callback::ChannelNameInterner::new();
        let mut callbacks = callback::CallbackNameInterner::new();
        let callback_name = Arc::new(callback::CallbackName::from("probe"));
        let callback_id = callbacks.intern(callback_name.as_str());
        let source = callback::Context::new(
            FrameworkTime::from_nanos(7),
            &callback_name,
            callback_id,
            &channels,
            &callbacks,
            &stop,
        );
        let view = context(&source);
        view.request_stop();
        assert!(stopped.load(Ordering::SeqCst));
        assert!(Context::default().stop_context.is_null());
        Context::default().request_stop();
    }

    #[test]
    fn context_exposes_interned_names() {
        let mut channels = callback::ChannelNameInterner::new();
        let channel_id = channels.intern("input");
        let mut callbacks = callback::CallbackNameInterner::new();
        let callback_id = callbacks.intern("probe");
        let callback_name = Arc::new(callback::CallbackName::from("probe"));
        let source = callback::Context::new(
            FrameworkTime::from_nanos(7),
            &callback_name,
            callback_id,
            &channels,
            &callbacks,
            &callback::executor::NoopStopSignal,
        );
        let view = context(&source);
        assert_eq!(view.callback_id(), callback_id.index() as u32);

        // SAFETY: `view` borrows tables that outlive this test body.
        let channel_names = unsafe { &*view.channel_names.interner };
        // SAFETY: `view` borrows tables that outlive this test body.
        let callback_names = unsafe { &*view.callback_names.interner };

        assert_eq!(channel_names.count(), 1);
        let channel = channel_names.name(channel_id.index() as u32);
        assert!(channel.found);
        assert_eq!(channel.name, "input");
        let channel_lookup = channel_names.id("input");
        assert!(channel_lookup.found);
        assert_eq!(channel_lookup.id, channel_id.index() as u32);
        assert!(!channel_names.id("missing").found);

        assert_eq!(callback_names.count(), 1);
        let callback = callback_names.name(callback_id.index() as u32);
        assert!(callback.found);
        assert_eq!(callback.name, "probe");
        let callback_lookup = callback_names.id("probe");
        assert!(callback_lookup.found);
        assert_eq!(callback_lookup.id, callback_id.index() as u32);
        assert!(!callback_names.name(u32::MAX).found);
    }
}
