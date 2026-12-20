C++ bindings for cfw callbacks using `cxx`.

Mainly LLM generated at the moment, just testing things out.

## Interned names

`cfw::Context` carries the executor's interned-name tables as members, with
zero-allocation `std::optional` lookups:

```cpp
if (auto id = context.callback_names.id("fizz_buzz")) {
    if (auto name = context.callback_names.name(*id)) {
        // *name is a std::string_view into the interner.
    }
}
```

The returned views are only valid while the executor's interner tables are
alive.

`cfw::Context` also carries the registered name of the currently running
callback as a zero-copy `std::string_view`:

```cpp
void MyCallback::run(MyCxxInputs& inputs, MyCxxOutputs& outputs,
                     const Context& context) {
    std::string_view name = context.callback_name();
}
```

The view is only valid during the C++ `run` call; copy it into a `std::string`
if retaining it.

## Stopping the executor

C++ callbacks can ask the executor to stop through the context:

```cpp
void MyCallback::run(MyCxxInputs& inputs, MyCxxOutputs& outputs,
                     const Context& context) {
    context.request_stop();
}
```

The current callback finishes normally and commits its outputs; no new work is
scheduled afterwards. The context is only valid during the C++ `run` call.

## Repeated endpoints

Generated bridges also emit a C++ shim header (`*_cxx_bridge.h`) that includes
the cxx-generated header and adds typed per-slot proxy views for repeated
inputs and outputs:

```cpp
#include "my_crate/my_callback_gen/my_callback_cxx_bridge.h"

void MyCallback::run(MyCallbackCxxInputs& raw_inputs,
                     MyCallbackCxxOutputs& raw_outputs,
                     const Context&) {
    MyCallbackInputsInputView inputs(raw_inputs);
    for (auto slot : inputs) {
        if (slot.has_value()) {
            // slot.value(), slot.len(), slot.pop(), ...
        }
    }
}
```

Repeated endpoints omit `channel:` in their declarations and receive their
channel lists from graph registration (`input_channels` / `output_channels`).

## iceoryx2 endpoints

C++ callbacks support single and repeated iceoryx2 data endpoints alongside
event inputs and notification outputs:

- `Iox2OptionalInput<T>` / `Iox2RequiredInput<T>` / `Iox2Output<T>` for single data channels. `Iox2RequiredInput<T>` gates execution like `RequiredInput<T>`; pair it with an `Iox2Event`, timer, or other trigger.
- `Iox2SpanInput<T>` / `Iox2RequiredSpanInput<T>` for prepared iox2 spans. Required spans take `capacity` and `min_count` and gate execution like `RequiredSpan<T>`.
- `Iox2OutputSpan<T>` (requires `capacity`) for taking multiple iox2 output samples through the same `SpanHandle` interface as native `OutputSpan<T>`.
- `Iox2Event` for event inputs:
  - `foo_count()` returns the summed notification count.
  - `foo_len()`, `foo_event_id(index)`, and `foo_record_count(index)` expose
    individual records.
- `Iox2NotifyOutput` sends a notification with `foo_send()`.
- `Iox2RepeatedInput<T>` / `Iox2RepeatedOutput<T>` for repeated groups whose
  channels come from registration.

Iceoryx2 payloads must satisfy iceoryx2's `ZeroCopySend` requirements, so
heap-owning types like `String` cannot be used. In Bazel, set `iox2 = True` on
`cfw_cxx_callback` when declaring iceoryx2 endpoints.
