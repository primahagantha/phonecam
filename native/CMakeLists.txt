cmake_minimum_required(VERSION 3.20)

# PhoneCam Windows virtual camera native components:
# - Media Foundation software camera source (Windows 11 22H2+, MFCreateVirtualCamera)
# - User-mode DirectShow COM capture filter (Windows 10 1809+ and Windows 11)
project(PhoneCamVirtualCameraNative LANGUAGES CXX)

if(NOT WIN32)
    message(FATAL_ERROR "PhoneCam virtual camera native components currently target Windows only.")
endif()

set(CMAKE_CXX_STANDARD 17)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)

if(NOT CMAKE_BUILD_TYPE AND NOT CMAKE_CONFIGURATION_TYPES)
    set(CMAKE_BUILD_TYPE Release CACHE STRING "" FORCE)
endif()

# Targeting 10.0.26100 keeps the Media Foundation virtual camera headers
# (mfvirtualcamera.h) and frame-server integration available.
add_compile_definitions(
    UNICODE
    _UNICODE
    WIN32_LEAN_AND_MEAN
    NOMINMAX
    _WIN32_WINNT=0x0A00
    NTDDI_VERSION=0x0A00000B
)

if(MSVC)
    add_compile_options(/W4 /permissive- /EHsc /utf-8 /Zc:__cplusplus)
    set(CMAKE_MSVC_RUNTIME_LIBRARY "MultiThreaded$<$<CONFIG:Debug>:Debug>DLL")
endif()

set(CMAKE_RUNTIME_OUTPUT_DIRECTORY ${CMAKE_BINARY_DIR}/bin)
set(CMAKE_LIBRARY_OUTPUT_DIRECTORY ${CMAKE_BINARY_DIR}/bin)

add_subdirectory(virtual-camera)
add_subdirectory(directshow-camera)
enable_testing()
add_subdirectory(tests)
