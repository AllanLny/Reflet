#include "reflet/http.hpp"

#include <cctype>
#include <string>

namespace reflet {

namespace {

std::string_view trim(std::string_view value) {
  while (!value.empty() && (value.front() == ' ' || value.front() == '\t')) {
    value.remove_prefix(1);
  }
  while (!value.empty() && (value.back() == ' ' || value.back() == '\t' || value.back() == '\r')) {
    value.remove_suffix(1);
  }
  return value;
}

std::string lower(std::string_view value) {
  std::string out(value);
  for (char& c : out) c = static_cast<char>(std::tolower(static_cast<unsigned char>(c)));
  return out;
}

}  // namespace

std::size_t http_head_end(std::string_view data) {
  std::size_t pos = data.find("\r\n\r\n");
  if (pos == std::string_view::npos) return std::string_view::npos;
  return pos + 4;
}

bool parse_http_headers(std::string_view data, std::vector<HttpHeader>& headers) {
  headers.clear();
  std::size_t pos = 0;
  while (pos < data.size()) {
    std::size_t end = data.find("\r\n", pos);
    if (end == std::string_view::npos) end = data.size();
    std::string_view line = data.substr(pos, end - pos);
    pos = end + 2;
    if (line.empty()) break;
    std::size_t colon = line.find(':');
    if (colon == std::string_view::npos) return false;
    HttpHeader header;
    header.name = std::string(line.substr(0, colon));
    header.value = std::string(trim(line.substr(colon + 1)));
    headers.push_back(std::move(header));
  }
  return true;
}

bool parse_http_response_head(std::string_view data, HttpResponseHead& head) {
  std::size_t end = http_head_end(data);
  if (end == std::string_view::npos) return false;

  std::string_view block = data.substr(0, end);
  std::size_t line_end = block.find("\r\n");
  if (line_end == std::string_view::npos) return false;
  std::string_view status_line = block.substr(0, line_end);

  std::size_t first_space = status_line.find(' ');
  if (first_space == std::string_view::npos) return false;
  std::size_t second_space = status_line.find(' ', first_space + 1);
  std::string_view code = status_line.substr(
      first_space + 1, second_space == std::string_view::npos ? std::string_view::npos
                                                              : second_space - first_space - 1);
  head.status = 0;
  for (char c : code) {
    if (c < '0' || c > '9') return false;
    head.status = head.status * 10 + (c - '0');
  }
  if (second_space != std::string_view::npos) {
    head.reason = std::string(trim(status_line.substr(second_space + 1)));
  }

  return parse_http_headers(block.substr(line_end + 2), head.headers);
}

const std::string* http_header_value(const std::vector<HttpHeader>& headers,
                                     std::string_view name) {
  std::string wanted = lower(name);
  for (const HttpHeader& header : headers) {
    if (lower(header.name) == wanted) return &header.value;
  }
  return nullptr;
}

}  // namespace reflet
