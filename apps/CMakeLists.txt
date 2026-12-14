if(NOT WIN32)
    message(FATAL_ERROR "LoOS desktop apps are PE targets; use a Windows or MinGW-w64 toolchain")
endif()

enable_language(RC)

add_executable(localc WIN32 calc/calc.c calc/calc.rc)
set_target_properties(localc PROPERTIES OUTPUT_NAME "LoCalc")
target_include_directories(localc PRIVATE ${CMAKE_SOURCE_DIR}/branding)
if(MSVC)
    target_compile_options(localc PRIVATE /W4)
else()
    target_compile_options(localc PRIVATE -Wall -Wextra)
    target_link_options(localc PRIVATE -municode)
endif()
target_link_libraries(localc PRIVATE user32 gdi32)

add_executable(locmd loos-cmd/cmd.c)
set_target_properties(locmd PROPERTIES OUTPUT_NAME "LoCmd")
target_compile_definitions(locmd PRIVATE UNICODE _UNICODE _CRT_SECURE_NO_WARNINGS)
target_include_directories(locmd PRIVATE ${CMAKE_SOURCE_DIR}/branding)
if(MSVC)
    target_compile_options(locmd PRIVATE /W0)
else()
    target_compile_options(locmd PRIVATE -w)
    target_link_options(locmd PRIVATE -municode)
endif()
target_link_libraries(locmd PRIVATE kernel32 user32 shell32 advapi32 iphlpapi netapi32)

add_executable(lonotepad WIN32 loos-notepad/notepad.c loos-notepad/notepad.rc)
set_target_properties(lonotepad PROPERTIES OUTPUT_NAME "LoNotepad")
target_compile_definitions(lonotepad PRIVATE UNICODE _UNICODE _CRT_SECURE_NO_WARNINGS)
target_include_directories(lonotepad PRIVATE loos-notepad ${CMAKE_SOURCE_DIR}/branding)
if(MSVC)
    target_compile_options(lonotepad PRIVATE /W4)
else()
    target_compile_options(lonotepad PRIVATE -Wall -Wextra)
    target_link_options(lonotepad PRIVATE -municode)
endif()
target_link_libraries(lonotepad PRIVATE comdlg32 shell32 comctl32 winspool gdi32 ole32 uxtheme user32 kernel32 advapi32)

add_executable(lotaskmgr WIN32 loos-taskmgr/taskmgr.c loos-taskmgr/taskmgr.rc)
set_target_properties(lotaskmgr PROPERTIES OUTPUT_NAME "LoTaskMgr")
target_compile_definitions(lotaskmgr PRIVATE UNICODE _UNICODE _CRT_SECURE_NO_WARNINGS)
target_include_directories(lotaskmgr PRIVATE loos-taskmgr ${CMAKE_SOURCE_DIR}/branding)
if(MSVC)
    target_compile_options(lotaskmgr PRIVATE /W4)
else()
    target_compile_options(lotaskmgr PRIVATE -Wall -Wextra)
    target_link_options(lotaskmgr PRIVATE -municode)
endif()
target_link_libraries(lotaskmgr PRIVATE comctl32 comdlg32 user32 kernel32 gdi32 shell32 advapi32 psapi wtsapi32 version shlwapi iphlpapi pdh setupapi)

# CircleCraft is written in Rust: a single dependency-free source file built
# directly with rustc for the windows-gnu target; the .rc (manifest +
# version info) is compiled with windres and linked as an extra object.
find_program(LOOS_RUSTC rustc)
find_program(LOOS_WINDRES x86_64-w64-mingw32-windres)
if(LOOS_RUSTC AND LOOS_WINDRES AND NOT MSVC)
    set(_cc_res "${CMAKE_CURRENT_BINARY_DIR}/circlecraft.res.o")
    set(_cc_exe "${CMAKE_CURRENT_BINARY_DIR}/CircleCraft.exe")
    add_custom_command(
        OUTPUT "${_cc_res}" "${_cc_exe}"
        COMMAND "${LOOS_WINDRES}" -I "${CMAKE_SOURCE_DIR}/branding"
                "${CMAKE_CURRENT_SOURCE_DIR}/circlecraft/circlecraft.rc"
                -O coff -o "${_cc_res}"
        COMMAND "${LOOS_RUSTC}" --edition 2021 -O -C panic=abort -C strip=symbols
                --target x86_64-pc-windows-gnu
                "${CMAKE_CURRENT_SOURCE_DIR}/circlecraft/circlecraft.rs"
                -o "${_cc_exe}"
                "-C" "link-arg=${_cc_res}"
                -C link-arg=-luser32 -C link-arg=-lgdi32
                -C link-arg=-lopengl32 -C link-arg=-lkernel32
        DEPENDS "${CMAKE_CURRENT_SOURCE_DIR}/circlecraft/circlecraft.rs"
                "${CMAKE_CURRENT_SOURCE_DIR}/circlecraft/circlecraft.rc"
                "${CMAKE_CURRENT_SOURCE_DIR}/circlecraft/circlecraft.manifest"
        WORKING_DIRECTORY "${CMAKE_SOURCE_DIR}"
        COMMENT "Building CircleCraft (Rust)"
        VERBATIM)
    add_custom_target(locirclecraft DEPENDS "${_cc_exe}")
else()
    message(STATUS "CircleCraft (Rust) skipped: rustc/windres not found or MSVC")
endif()
