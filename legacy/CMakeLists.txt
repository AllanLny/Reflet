cmake_minimum_required(VERSION 3.20)
project(reflet LANGUAGES C CXX)

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)

enable_testing()
find_package(Threads REQUIRED)

include(FetchContent)
set(SECP256K1_ENABLE_MODULE_ECDH ON CACHE BOOL "" FORCE)
set(SECP256K1_ENABLE_MODULE_MUSIG OFF CACHE BOOL "" FORCE)
set(SECP256K1_BUILD_BENCHMARK OFF CACHE BOOL "" FORCE)
set(SECP256K1_BUILD_TESTS OFF CACHE BOOL "" FORCE)
set(SECP256K1_BUILD_EXHAUSTIVE_TESTS OFF CACHE BOOL "" FORCE)
set(SECP256K1_BUILD_CTIME_TESTS OFF CACHE BOOL "" FORCE)
set(SECP256K1_VALGRIND OFF CACHE BOOL "" FORCE)
FetchContent_Declare(secp256k1
  GIT_REPOSITORY https://github.com/bitcoin-core/secp256k1.git
  GIT_TAG v0.6.0
  GIT_SHALLOW TRUE
)
FetchContent_MakeAvailable(secp256k1)

add_library(reflet_core STATIC
  src/crypto.cpp
  src/config.cpp
  src/ctrl.cpp
  src/discovery.cpp
  src/ecdh.cpp
  src/feedback.cpp
  src/fec.cpp
  src/gkcrypt.cpp
  src/http.cpp
  src/input_mapping.cpp
  src/messages.cpp
  src/onboarding.cpp
  src/protobuf.cpp
  src/psn_auth.cpp
  src/psn_websocket.cpp
  src/psn_holepunch.cpp
  src/regist.cpp
  src/rpcrypt.cpp
  src/rudp.cpp
  src/session.cpp
  src/takion.cpp
  src/transport.cpp
  src/video.cpp
  src/video_apple.cpp
  third_party/chiaki_rpcrypt/rpcrypt.c
  third_party/chiaki_compat/evp_compat.c
)
target_include_directories(reflet_core PUBLIC include)
target_include_directories(reflet_core PRIVATE third_party/chiaki_compat)
target_link_libraries(reflet_core PRIVATE secp256k1)

if(APPLE)
  enable_language(OBJCXX)
  target_sources(reflet_core PRIVATE src/input_apple.mm src/audio_apple.mm src/render_metal.mm src/stream_settings.mm src/ui_appkit.mm src/psn_apple.mm src/psn_websocket.mm)
  set_source_files_properties(src/ui_appkit.mm src/psn_apple.mm src/psn_websocket.mm PROPERTIES COMPILE_OPTIONS "-fobjc-arc")
  target_link_libraries(reflet_core PRIVATE
    "-framework VideoToolbox" "-framework CoreMedia" "-framework CoreVideo"
    "-framework CoreFoundation" "-framework AppKit" "-framework Metal"
    "-framework QuartzCore" "-framework GameController" "-framework Network" "-framework Security" "-framework IOKit"
    "-framework AudioToolbox")
endif()

add_executable(reflet src/main.cpp)
target_link_libraries(reflet PRIVATE reflet_core)

add_executable(reflet_tests tests/test_main.cpp)
target_link_libraries(reflet_tests PRIVATE reflet_core Threads::Threads)

add_test(NAME reflet_tests COMMAND reflet_tests)

if(MSVC)
  target_compile_options(reflet_core PRIVATE /W4)
else()
  target_compile_options(reflet_core PRIVATE -Wall -Wextra -Wpedantic)
  target_compile_options(reflet PRIVATE -Wall -Wextra -Wpedantic)
  target_compile_options(reflet_tests PRIVATE -Wall -Wextra -Wpedantic)
endif()
