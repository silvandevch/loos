# ISO 9660 / Joliet / Rock Ridge is implemented by crates/loos-fs and exposed to C through crates/ffi under the same API.
add_library(loos_iso9660 INTERFACE)
target_include_directories(loos_iso9660 INTERFACE ${CMAKE_CURRENT_SOURCE_DIR})
if(TARGET loos_rust)
    target_link_libraries(loos_iso9660 INTERFACE loos_rust)
endif()
