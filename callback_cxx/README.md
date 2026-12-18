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
