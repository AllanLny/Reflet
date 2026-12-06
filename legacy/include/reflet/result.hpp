#pragma once

#include <string>
#include <utility>
#include <variant>

namespace reflet {

enum class ErrorCode {
  ok = 0,
  not_implemented,
  invalid_argument,
  unavailable,
  io,
  protocol,
};

struct Error {
  ErrorCode code{ErrorCode::ok};
  std::string message;
};

template <typename T>
class Result {
 public:
  Result(T value) : state_(std::move(value)) {}
  Result(Error error) : state_(std::move(error)) {}

  explicit operator bool() const { return std::holds_alternative<T>(state_); }

  T& value() { return std::get<T>(state_); }
  const T& value() const { return std::get<T>(state_); }

  const Error& error() const {
    static const Error no_error{ErrorCode::ok, {}};
    return std::holds_alternative<Error>(state_) ? std::get<Error>(state_) : no_error;
  }

 private:
  std::variant<T, Error> state_;
};

template <>
class Result<void> {
 public:
  Result() = default;
  Result(Error error) : error_(std::move(error)) {}

  explicit operator bool() const { return error_.code == ErrorCode::ok; }

  const Error& error() const { return error_; }

 private:
  Error error_{};
};

}  // namespace reflet
