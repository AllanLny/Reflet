#pragma once

#include <cstddef>
#include <string>
#include <string_view>
#include <vector>

namespace reflet {

struct HttpHeader {
  std::string name;
  std::string value;
};

struct HttpResponseHead {
  int status{0};
  std::string reason;
  std::vector<HttpHeader> headers;
};

// Returns the offset just past the blank line, or npos when incomplete.
std::size_t http_head_end(std::string_view data);

bool parse_http_response_head(std::string_view data, HttpResponseHead& head);
bool parse_http_headers(std::string_view data, std::vector<HttpHeader>& headers);

const std::string* http_header_value(const std::vector<HttpHeader>& headers,
                                     std::string_view name);

}  // namespace reflet
