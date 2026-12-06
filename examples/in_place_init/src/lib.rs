use core::mem::size_of;

use callback::output::Output;
use callback_macros::callback;
use pinned_init::{init, init_array_from_fn, pin_data};

pub struct MyCallbackManualInit {}
// A 15 MiB payload is far too large for any thread's stack.
#[cfg(not(miri))]
const LARGE_SIZE: usize = 15 * 1024 * 1024 / size_of::<u64>();
// Miri interprets every element write, so use a small payload there.
#[cfg(miri)]
const LARGE_SIZE: usize = 64 * 1024 / size_of::<u64>();

pub struct LargeMessage {
    big_array: [u64; LARGE_SIZE],
}

#[callback]
impl MyCallbackManualInit {
    fn run(&mut self, mut output_uninit: Output<LargeMessage>) {
        println!("MyCallbackManualInit run");
        let large_message_uninit = output_uninit.payload_uninit();
        let ptr = large_message_uninit.as_mut_ptr();
        // SAFETY: The loan provides exclusive access to this allocation. Raw
        // writes initialize every array element before assuming init.
        unsafe {
            let array_ptr = (&raw mut (*ptr).big_array).cast::<u64>();
            for index in 0..LARGE_SIZE {
                array_ptr.add(index).write(42);
            }
        }
        // SAFETY: The whole LargeMessage has been initialized.
        unsafe { output_uninit.assume_init() }.send();
    }
}

#[pin_data]
pub struct LargeMessagePinInit {
    big_array: [u64; LARGE_SIZE],
}

pub struct MyCallbackPinInit {}

#[callback]
impl MyCallbackPinInit {
    fn run(&mut self, output_uninit: Output<LargeMessagePinInit>) {
        println!("MyCallbackPinInit run");
        // pinned-init emits an unreachable fallback closure that constructs
        // the full struct on the stack. Clippy analyzes that dead closure even
        // though it is never called; the real initializer writes into the
        // arena slot.
        #[expect(
            clippy::large_stack_frames,
            reason = "pinned-init's generated fallback closure is dead code"
        )]
        let output_init = output_uninit.init(init!(LargeMessagePinInit {
            big_array <- init_array_from_fn(|_| 42)
        }));
        output_init.send();
    }
}

#[cfg(test)]
mod tests {

    use super::*;
    use testing::*;

    #[test]
    fn send_message() {
        let large_message_channel = "LargeMessage";
        let mut builder = UnitTestExecutorBuilder::new();
        builder
            .add_scheduled_callback(
                "in_place",
                MyCallbackManualInit {},
                std::time::Duration::from_millis(1),
                callback_graph::CallbackSchedule::on_start(),
            )
            .output_channel("output_uninit", large_message_channel);

        let large_message_subscriber =
            builder.add_test_subscriber::<LargeMessage>(large_message_channel);

        let setup = builder.allocate();
        let mut test_executor = setup.build();

        test_executor.step();

        let count = large_message_subscriber.consume(&test_executor, |index, message| {
            assert_eq!(index, 0);
            assert_eq!(
                message.header.published_at,
                callback::time::FrameworkTime::from_nanos(0)
            );
            for (index, element) in message.message.big_array.iter().enumerate() {
                assert_eq!(*element, 42, "Index {} was not 42", index);
            }
        });
        assert_eq!(count, 1);
    }

    #[test]
    fn send_message_pin_init() {
        let large_message_channel = "LargeMessagePinInit";
        let mut builder = UnitTestExecutorBuilder::new();
        builder
            .add_scheduled_callback(
                "in_place",
                MyCallbackPinInit {},
                std::time::Duration::from_millis(1),
                callback_graph::CallbackSchedule::on_start(),
            )
            .output_channel("output_uninit", large_message_channel);

        let large_message_subscriber =
            builder.add_test_subscriber::<LargeMessagePinInit>(large_message_channel);

        let setup = builder.allocate();
        let mut test_executor = setup.build();

        test_executor.step();

        let count = large_message_subscriber.consume(&test_executor, |index, message| {
            assert_eq!(index, 0);
            assert_eq!(
                message.header.published_at,
                callback::time::FrameworkTime::from_nanos(0)
            );
            for (index, element) in message.message.big_array.iter().enumerate() {
                assert_eq!(*element, 42, "Index {} was not 42", index);
            }
        });
        assert_eq!(count, 1);
    }
}
