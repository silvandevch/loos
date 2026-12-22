# Crypto (SHA-256 / HMAC / PBKDF2 / AES) is implemented by crates/loos-security and exposed to C through
# crates/ffi (hosted) and crates/kffi (freestanding kernel) under the same C API and symbols.
add_library(loos_crypto INTERFACE)
target_include_directories(loos_crypto INTERFACE ${CMAKE_CURRENT_SOURCE_DIR})
if(TARGET loos_rust)
    target_link_libraries(loos_crypto INTERFACE loos_rust)
endif()
