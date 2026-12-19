#include "callback_cxx/src/output.hpp"

#include <gtest/gtest.h>

#include <cstddef>
#include <memory>
#include <new>
#include <optional>
#include <stdexcept>
#include <utility>

namespace {

using cfw::Output;
using cfw::OutputUninit;
using cfw::SpanEntryOutcome;
using cfw::SpanEntryStatus;
using cfw::SpanHandle;

struct Tracker {
    static int constructed;
    static int destroyed;

    static void reset() {
        constructed = 0;
        destroyed = 0;
    }

    explicit Tracker(int value) : value(value) { ++constructed; }
    Tracker(const Tracker&) = delete;
    Tracker& operator=(const Tracker&) = delete;
    Tracker(Tracker&& other) noexcept : value(other.value) { ++constructed; }
    Tracker& operator=(Tracker&&) = delete;
    ~Tracker() { ++destroyed; }

    int value = 0;
};

int Tracker::constructed = 0;
int Tracker::destroyed = 0;

struct SlotState {
    int sends = 0;
    int discards = 0;
    std::size_t last_index = 0;
};

void send_slot(void* context, std::size_t index) {
    auto* state = static_cast<SlotState*>(context);
    ++state->sends;
    state->last_index = index;
}

void discard_slot(void* context, std::size_t index) {
    auto* state = static_cast<SlotState*>(context);
    ++state->discards;
    state->last_index = index;
}

struct TakeEntryState {
    alignas(Tracker) unsigned char storage[sizeof(Tracker)];
    SlotState slots;
    SpanEntryStatus status = SpanEntryStatus::Taken;
};

SpanEntryOutcome take_uninit(void* context) {
    auto* state = static_cast<TakeEntryState*>(context);
    OutputUninit output;
    output.payload = state->storage;
    output.context = &state->slots;
    output.send = send_slot;
    output.discard = discard_slot;
    output.index = 4;
    return {output, state->status};
}

SpanEntryOutcome take_initialized(void* context, void* staged) {
    auto* state = static_cast<TakeEntryState*>(context);
    int value = static_cast<Tracker*>(staged)->value;
    auto* placed = ::new (static_cast<void*>(state->storage)) Tracker(value);
    OutputUninit output;
    output.payload = placed;
    output.context = &state->slots;
    output.discard = discard_slot;
    output.index = 9;
    return {output, state->status};
}

TEST(OutputTest, InitializesMovesAndSends) {
    Tracker::reset();
    SlotState slots;
    alignas(Tracker) unsigned char storage[sizeof(Tracker)];
    OutputUninit uninit;
    uninit.payload = storage;
    uninit.context = &slots;
    uninit.send = send_slot;
    uninit.discard = discard_slot;
    uninit.index = 3;

    auto output = std::move(uninit).init<Tracker>(41);
    EXPECT_FALSE(uninit);  // NOLINT(bugprone-use-after-move): moved-from state is checked intentionally.
    EXPECT_TRUE(output);
    EXPECT_EQ(output.value().value, 41);
    EXPECT_EQ(Tracker::constructed, 1);
    EXPECT_EQ(Tracker::destroyed, 0);

    Output<Tracker> moved = std::move(output);
    EXPECT_FALSE(output);  // NOLINT(bugprone-use-after-move): moved-from state is checked intentionally.
    EXPECT_TRUE(moved);
    EXPECT_EQ(moved.value().value, 41);

    std::move(moved).send();
    EXPECT_FALSE(moved);  // NOLINT(bugprone-use-after-move): moved-from state is checked intentionally.
    EXPECT_EQ(slots.sends, 1);
    EXPECT_EQ(slots.discards, 0);
    EXPECT_EQ(slots.last_index, 3);
    EXPECT_EQ(Tracker::destroyed, 0);
    std::destroy_at(reinterpret_cast<Tracker*>(storage));
    EXPECT_EQ(Tracker::destroyed, 1);
}

TEST(OutputTest, DropDestroysAndDiscards) {
    Tracker::reset();
    SlotState slots;
    alignas(Tracker) unsigned char storage[sizeof(Tracker)];
    OutputUninit uninit;
    uninit.payload = storage;
    uninit.context = &slots;
    uninit.send = send_slot;
    uninit.discard = discard_slot;
    uninit.index = 5;

    {
        auto output = std::move(uninit).init<Tracker>(7);
        EXPECT_EQ(output.value().value, 7);
    }

    EXPECT_EQ(slots.sends, 0);
    EXPECT_EQ(slots.discards, 1);
    EXPECT_EQ(slots.last_index, 5);
    EXPECT_EQ(Tracker::constructed, 1);
    EXPECT_EQ(Tracker::destroyed, 1);
}

TEST(OutputTest, EmptyUninitMakesEmptyOutput) {
    Tracker::reset();
    SlotState slots;
    OutputUninit uninit;
    uninit.context = &slots;
    uninit.send = send_slot;
    uninit.discard = discard_slot;
    auto output = std::move(uninit).init<Tracker>(1);
    EXPECT_FALSE(output);
    EXPECT_EQ(Tracker::constructed, 0);
    EXPECT_EQ(Tracker::destroyed, 0);
}

TEST(OutputTest, SpanHandleTakesAndRejectsEntries) {
    Tracker::reset();
    TakeEntryState state;
    SpanHandle handle;
    handle.context = &state;
    handle.take_entry_uninit_fn = take_uninit;
    handle.take_entry_fn = take_initialized;

    auto uninit = handle.take_entry_uninit();
    ASSERT_TRUE(uninit.has_value());
    if (!uninit.has_value()) {
        return;
    }
    OutputUninit entry = *uninit;
    auto output = std::move(entry).init<Tracker>(12);
    EXPECT_EQ(output.value().value, 12);
    std::move(output).send();
    EXPECT_EQ(state.slots.sends, 1);
    std::destroy_at(reinterpret_cast<Tracker*>(state.storage));

    state.status = SpanEntryStatus::Full;
    EXPECT_FALSE(handle.take_entry_uninit().has_value());
    state.status = SpanEntryStatus::Taken;
    state.slots = {};
    auto initialized = handle.take_entry(Tracker(33));
    ASSERT_TRUE(initialized.has_value());
    if (!initialized.has_value()) {
        return;
    }
    EXPECT_EQ(initialized->value().value, 33);
    initialized.reset();
    EXPECT_EQ(state.slots.discards, 1);
    std::destroy_at(reinterpret_cast<Tracker*>(state.storage));

    state.status = SpanEntryStatus::ArenaExhausted;
    EXPECT_THROW((void)handle.take_entry_uninit(), std::runtime_error);
    EXPECT_THROW((void)handle.take_entry(Tracker(1)), std::runtime_error);
    state.status = SpanEntryStatus::Full;
    EXPECT_FALSE(handle.take_entry(Tracker(1)).has_value());
}

}  // namespace
