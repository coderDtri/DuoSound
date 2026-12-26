cmake_minimum_required(VERSION 3.22.1)
project(duosound_opus C CXX)

set(CMAKE_CXX_STANDARD 17)
set(CMAKE_POSITION_INDEPENDENT_CODE ON)

# Reuse verified official libopus 1.5.2 source tarball in repo root
set(OPUS_SRC "${CMAKE_CURRENT_SOURCE_DIR}/../../../../../third_party/opus-1.5.2")
if(NOT EXISTS "${OPUS_SRC}/CMakeLists.txt")
    message(FATAL_ERROR "Missing verified libopus source at ${OPUS_SRC}")
endif()

set(BUILD_SHARED_LIBS OFF CACHE BOOL "" FORCE)
set(OPUS_BUILD_TESTING OFF CACHE BOOL "" FORCE)
set(OPUS_BUILD_PROGRAMS OFF CACHE BOOL "" FORCE)
set(OPUS_BUILD_SHARED_LIBRARY OFF CACHE BOOL "" FORCE)
set(OPUS_INSTALL_PKG_CONFIG_MODULE OFF CACHE BOOL "" FORCE)
set(OPUS_INSTALL_CMAKE_CONFIG_MODULE OFF CACHE BOOL "" FORCE)

add_subdirectory("${OPUS_SRC}" "${CMAKE_CURRENT_BINARY_DIR}/opus")

add_library(duosound_opus SHARED opus_jni.cpp)
target_include_directories(duosound_opus PRIVATE "${OPUS_SRC}/include")
target_link_libraries(duosound_opus PRIVATE opus log)
# Enforce 16 KB ELF page-size alignment for Android 15/16 (targetSdk 36)
target_link_options(duosound_opus PRIVATE "-Wl,-z,max-page-size=16384")
