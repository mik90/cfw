//! Wire layout owned by the iceoryx2 transport.
use callback::{
    message::{Message, MessageHeader},
    time::FrameworkTime,
};
use iceoryx2::prelude::ZeroCopySend;
use std::fmt::Debug;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, ZeroCopySend)]
pub(crate) struct WireHeader {
    pub(crate) published_at_ns: i64,
    pub(crate) publisher_index: u32,
    pub(crate) batch_index: u32,
}

impl WireHeader {
    pub(crate) fn from_header(header: MessageHeader) -> Self {
        Self {
            published_at_ns: header.published_at.to_nanoseconds(),
            publisher_index: header.publisher_index,
            batch_index: header.batch_index,
        }
    }

    pub(crate) fn to_header(self) -> MessageHeader {
        MessageHeader {
            published_at: FrameworkTime::from_nanos(self.published_at_ns),
            publisher_index: self.publisher_index,
            batch_index: self.batch_index,
        }
    }
}

#[repr(C)]
#[derive(Debug)]
pub(crate) struct WireMessage<T> {
    pub(crate) header: WireHeader,
    pub(crate) message: T,
}

// SAFETY: WireMessage is repr(C) and only contains WireHeader (repr(C),
// ZeroCopySend) and T (bound to ZeroCopySend), so its layout is self-contained.
unsafe impl<T: Debug + ZeroCopySend> ZeroCopySend for WireMessage<T> {}

impl<T: Debug> WireMessage<T> {
    pub(crate) fn as_framework_message(&self) -> &Message<T> {
        // SAFETY: WireHeader has the same repr(C) layout as MessageHeader
        // (i64 + u32 + u32 in both), and WireMessage<T> has the same repr(C)
        // layout as Message<T> (header followed by T). The layout tests below
        // pin these invariants.
        unsafe { &*(self as *const Self).cast::<Message<T>>() }
    }
}

impl<T: Debug + ZeroCopySend> WireMessage<T> {
    pub(crate) fn new(header: MessageHeader, message: T) -> Self {
        Self {
            header: WireHeader::from_header(header),
            message,
        }
    }

    pub(crate) fn header(&self) -> MessageHeader {
        self.header.to_header()
    }
}

/// Access a wire message as the framework view used by callbacks and observers.
pub(crate) fn to_framework_message<T: Debug + ZeroCopySend>(
    message: &WireMessage<T>,
) -> Message<&T> {
    Message {
        header: message.header(),
        message: &message.message,
    }
}

#[cfg(test)]
mod layout_tests {
    use super::*;
    use core::mem::{align_of, offset_of, size_of};

    #[repr(C)]
    #[repr(align(16))]
    #[derive(Debug, ZeroCopySend)]
    struct Align16 {
        data: [u8; 16],
    }

    fn assert_zero_copy<T: ZeroCopySend>() {}

    #[test]
    fn wire_layout_is_stable() {
        assert_eq!(size_of::<WireHeader>(), 16);
        assert_eq!(align_of::<WireHeader>(), 8);
        assert_eq!(offset_of!(WireMessage<u64>, header), 0);
        assert_eq!(offset_of!(WireMessage<u64>, message), 16);
        assert_eq!(size_of::<WireMessage<u64>>(), 24);
        assert_eq!(size_of::<WireMessage<Align16>>(), 32);
        assert_eq!(size_of::<WireHeader>(), size_of::<MessageHeader>());
        assert_eq!(size_of::<WireMessage<u64>>(), size_of::<Message<u64>>());
        assert_eq!(
            offset_of!(WireMessage<u64>, message),
            offset_of!(Message<u64>, message)
        );
        assert_zero_copy::<WireMessage<Align16>>();
    }
}
