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
