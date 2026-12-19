#pragma once

#include <cstddef>
#include <iterator>

namespace cfw {

/// Generic iterable view over a repeated endpoint's raw FFI view.
///
/// `Count` and the slot methods are member-function pointers on `Raw`, supplied
/// by the generated shim header. The view and slots only borrow the raw view
/// for the duration of the C++ callback `run` call.
template <typename Raw, auto Count, typename SlotType>
class RepeatedView {
  public:
    using Slot = SlotType;

    class iterator {
      public:
        using iterator_category = std::forward_iterator_tag;
        using value_type = SlotType;
        using difference_type = std::ptrdiff_t;
        using pointer = void;
        using reference = SlotType;

        iterator(Raw& view, std::size_t index) noexcept
            : view_(&view), index_(index) {}

        SlotType operator*() const noexcept { return SlotType(*view_, index_); }
        iterator& operator++() noexcept {
            ++index_;
            return *this;
        }
        iterator operator++(int) noexcept {
            iterator copy = *this;
            ++index_;
            return copy;
        }
        bool operator==(const iterator& other) const noexcept {
            return view_ == other.view_ && index_ == other.index_;
        }
        bool operator!=(const iterator& other) const noexcept {
            return !(*this == other);
        }

      private:
        Raw* view_;
        std::size_t index_;
    };

    explicit RepeatedView(Raw& view) noexcept : view_(&view) {}

    std::size_t size() const noexcept { return (view_->*Count)(); }
    bool empty() const noexcept { return size() == 0; }
    Slot operator[](std::size_t index) noexcept { return Slot(*view_, index); }
    iterator begin() const noexcept { return iterator(*view_, 0); }
    iterator end() const noexcept { return iterator(*view_, size()); }

  private:
    Raw* view_;
};

/// Per-slot proxy for a required repeated input.
template <typename Raw, auto Value, auto Header>
class RepeatedRequiredInputSlot {
  public:
    RepeatedRequiredInputSlot(Raw& view, std::size_t index) noexcept
        : view_(&view), index_(index) {}

    std::size_t index() const noexcept { return index_; }
    decltype(auto) value() const { return (view_->*Value)(index_); }
    decltype(auto) header() const { return (view_->*Header)(index_); }

  private:
    Raw* view_;
    std::size_t index_;
};

/// Per-slot proxy for an optional repeated input.
template <typename Raw, auto HasValue, auto Len, auto Value, auto TryValue,
          auto At, auto Pop, auto Clear, auto Header>
class RepeatedOptionalInputSlot {
  public:
    RepeatedOptionalInputSlot(Raw& view, std::size_t index) noexcept
        : view_(&view), index_(index) {}

    std::size_t index() const noexcept { return index_; }
    bool has_value() const { return (view_->*HasValue)(index_); }
    std::size_t len() const { return (view_->*Len)(index_); }
    bool empty() const { return len() == 0; }
    decltype(auto) value() const { return (view_->*Value)(index_); }
    decltype(auto) try_value() const { return (view_->*TryValue)(index_); }
    decltype(auto) at(std::size_t message) const {
        return (view_->*At)(index_, message);
    }
    bool pop() { return (view_->*Pop)(index_); }
    void clear() { (view_->*Clear)(index_); }
    decltype(auto) header() const { return (view_->*Header)(index_); }

  private:
    Raw* view_;
    std::size_t index_;
};

/// Per-slot proxy for a repeated output.
template <typename Raw, auto Value, auto Send>
class RepeatedOutputSlot {
  public:
    RepeatedOutputSlot(Raw& view, std::size_t index) noexcept
        : view_(&view), index_(index) {}

    std::size_t index() const noexcept { return index_; }
    decltype(auto) value() { return (view_->*Value)(index_); }
    void send() { (view_->*Send)(index_); }

  private:
    Raw* view_;
    std::size_t index_;
};

} // namespace cfw
