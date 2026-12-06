#pragma once

#include <string>

#include "reflet/feedback.hpp"
#include "reflet/result.hpp"

namespace reflet {

// Reads the pads GameController reports (USB and wireless), merging them into
// one controller state so any connected pad drives the session.
class InputSource {
 public:
  InputSource();
  ~InputSource();
  InputSource(const InputSource&) = delete;
  InputSource& operator=(const InputSource&) = delete;

  bool available() const;
  Result<bool> start();
  ControllerState poll();
  // Vendor name of the pad feeding player 1, or "" when none is connected.
  std::string controller_name() const;
  void stop();

 private:
  void* state_{nullptr};
};

}  // namespace reflet
