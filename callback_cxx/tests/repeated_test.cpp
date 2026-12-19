#include "callback_cxx/src/repeated.hpp"

#include <gtest/gtest.h>

#include <cstddef>
#include <stdexcept>
#include <vector>

namespace {

struct MockRaw {
    std::vector<int> values = {10, 20, 30};
    std::vector<int> headers = {1, 2, 3};
    std::vector<std::vector<int>> messages = {{4, 5}, {}, {6}};
    std::vector<bool> present = {true, false, true};
    std::vector<bool> popped = {false, false, false};
    std::vector<int> clears = {0, 0, 0};
    std::vector<bool> sent = {false, false, false};

    std::size_t count() const { return values.size(); }
    int value(std::size_t index) const { return values[index]; }
    int value_mut(std::size_t index) { return values[index]; }
    int header(std::size_t index) const { return headers[index]; }
    bool has_value(std::size_t index) const { return present[index]; }
    std::size_t len(std::size_t index) const { return messages[index].size(); }
    const int* try_value(std::size_t index) const { return present[index] ? &values[index] : nullptr; }
    int at(std::size_t index, std::size_t message) const { return messages[index].at(message); }
    bool pop(std::size_t index) {
        popped[index] = true;
        return true;
    }
    void clear(std::size_t index) { ++clears[index]; }
    void send(std::size_t index) { sent[index] = true; }
};

struct MockSlot {
    MockSlot(MockRaw& raw, std::size_t index) : raw(&raw), index(index) {}

    int value() const { return raw->values[index]; }

    MockRaw* raw;
    std::size_t index;
};

TEST(RepeatedTest, ViewIteratesSlots) {
    MockRaw raw;
    using View = cfw::RepeatedView<MockRaw, &MockRaw::count, MockSlot>;
    View view(raw);

    EXPECT_EQ(view.size(), 3);
    EXPECT_FALSE(view.empty());
    EXPECT_EQ(view[1].value(), 20);

    std::size_t total = 0;
    for (MockSlot slot : view) {
        total += static_cast<std::size_t>(slot.value());
    }
    EXPECT_EQ(total, 60);

    auto it = view.begin();
    auto copy = it++;
    EXPECT_EQ((*copy).value(), 10);
    EXPECT_EQ((*it).value(), 20);
    EXPECT_NE(it, copy);
    ++it;
    EXPECT_NE(it, view.end());
    ++it;
    EXPECT_EQ(it, view.end());
}

TEST(RepeatedTest, RequiredInputSlotForwardsAccess) {
    MockRaw raw;
    using Slot = cfw::RepeatedRequiredInputSlot<MockRaw, &MockRaw::value, &MockRaw::header>;
    Slot slot(raw, 2);
    EXPECT_EQ(slot.index(), 2);
    EXPECT_EQ(slot.value(), 30);
    EXPECT_EQ(slot.header(), 3);
}

TEST(RepeatedTest, OptionalInputSlotForwardsAccess) {
    MockRaw raw;
    using Slot = cfw::RepeatedOptionalInputSlot<MockRaw, &MockRaw::has_value, &MockRaw::len, &MockRaw::value,
                                                &MockRaw::try_value, &MockRaw::at, &MockRaw::pop, &MockRaw::clear,
                                                &MockRaw::header>;
    Slot slot(raw, 0);
    EXPECT_EQ(slot.index(), 0);
    EXPECT_TRUE(slot.has_value());
    EXPECT_EQ(slot.len(), 2);
    EXPECT_FALSE(slot.empty());
    EXPECT_EQ(slot.value(), 10);
    ASSERT_NE(slot.try_value(), nullptr);
    EXPECT_EQ(*slot.try_value(), 10);
    EXPECT_EQ(slot.at(1), 5);
    EXPECT_TRUE(slot.pop());
    EXPECT_TRUE(raw.popped[0]);
    slot.clear();
    EXPECT_EQ(raw.clears[0], 1);
    EXPECT_EQ(slot.header(), 1);

    Slot absent(raw, 1);
    EXPECT_FALSE(absent.has_value());
    EXPECT_EQ(absent.try_value(), nullptr);
    EXPECT_TRUE(absent.empty());
    EXPECT_THROW((void)absent.at(0), std::out_of_range);
}

TEST(RepeatedTest, OutputSlotForwardsSend) {
    MockRaw raw;
    auto slot = cfw::RepeatedOutputSlot<MockRaw, &MockRaw::value_mut, &MockRaw::send>(raw, 1);
    EXPECT_EQ(slot.index(), 1);
    EXPECT_EQ(slot.value(), 20);
    slot.send();
    EXPECT_TRUE(raw.sent[1]);
}

}  // namespace
