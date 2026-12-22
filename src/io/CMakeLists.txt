# Block-device validation/dispatch lives in crates/ffi (crates/ffi/src/block.rs) behind the same C API.
add_library(loos_block INTERFACE)
target_include_directories(loos_block INTERFACE ${CMAKE_CURRENT_SOURCE_DIR})
if(TARGET loos_rust)
    target_link_libraries(loos_block INTERFACE loos_rust)
endif()
