# Host-testable kernel helpers live in crates/ffi behind the original C ABI:
# core.rs (run queue, syscall table, user ranges) and mem.rs (section/view/COW model).
add_library(loos_kernel_core INTERFACE)
target_include_directories(loos_kernel_core INTERFACE ${CMAKE_CURRENT_SOURCE_DIR})
add_library(loos_kernel_mm INTERFACE)
target_include_directories(loos_kernel_mm INTERFACE ${CMAKE_CURRENT_SOURCE_DIR})

if(TARGET loos_rust)
    target_link_libraries(loos_kernel_core INTERFACE loos_rust)
    target_link_libraries(loos_kernel_mm INTERFACE loos_rust)
endif()
