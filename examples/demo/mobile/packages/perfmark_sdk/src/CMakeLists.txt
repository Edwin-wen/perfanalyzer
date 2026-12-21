cmake_minimum_required(VERSION 3.16)

project(perfmark_sdk_library VERSION 1.0.0 LANGUAGES CXX)

# The demo plugin embeds the repo's single-source profiler_sdk (six-platform
# native tracing SDK) instead of duplicating its sources.
set(PROFILER_SDK_DIR "${CMAKE_CURRENT_SOURCE_DIR}/../../../../../../profiler_sdk")
if(NOT EXISTS "${PROFILER_SDK_DIR}/include/profiler_sdk.h")
  message(FATAL_ERROR "profiler_sdk not found at ${PROFILER_SDK_DIR}")
endif()

set(PERFMARK_SOURCES
  "${CMAKE_CURRENT_SOURCE_DIR}/perfmark_sdk.cpp"
  "${PROFILER_SDK_DIR}/src/profiler_core.cpp"
)

set(PERFMARK_IS_OHOS FALSE)
if(ANDROID)
  list(APPEND PERFMARK_SOURCES "${PROFILER_SDK_DIR}/src/backend_android.cpp")
elseif(CMAKE_SYSTEM_NAME MATCHES "^(OHOS|HarmonyOS|OpenHarmony)$" OR (DEFINED OHOS AND OHOS))
  set(PERFMARK_IS_OHOS TRUE)
  list(APPEND PERFMARK_SOURCES "${PROFILER_SDK_DIR}/src/backend_harmony.cpp")
elseif(APPLE)
  enable_language(OBJCXX)
  list(APPEND PERFMARK_SOURCES "${PROFILER_SDK_DIR}/src/backend_apple.mm")
else()
  list(APPEND PERFMARK_SOURCES "${PROFILER_SDK_DIR}/src/backend_linux.cpp")
endif()

add_library(perfmark_sdk SHARED ${PERFMARK_SOURCES})

set_target_properties(perfmark_sdk PROPERTIES
  PUBLIC_HEADER "${CMAKE_CURRENT_SOURCE_DIR}/perfmark_sdk.h"
  OUTPUT_NAME "perfmark_sdk"
  CXX_VISIBILITY_PRESET default
)

target_include_directories(perfmark_sdk
  PUBLIC "${CMAKE_CURRENT_SOURCE_DIR}"
  PRIVATE "${PROFILER_SDK_DIR}/include"
)
target_compile_features(perfmark_sdk PUBLIC cxx_std_17)
target_compile_definitions(perfmark_sdk PUBLIC DART_SHARED_LIB)

find_package(Threads REQUIRED)
target_link_libraries(perfmark_sdk PRIVATE Threads::Threads)

if(CMAKE_DL_LIBS)
  target_link_libraries(perfmark_sdk PRIVATE ${CMAKE_DL_LIBS})
endif()

if(PERFMARK_IS_OHOS)
  # HarmonyOS NDK: HiTrace C API lives in libhitrace_ndk.z.so.
  find_library(HITRACE_NDK_LIB NAMES hitrace_ndk.z)
  if(HITRACE_NDK_LIB)
    target_link_libraries(perfmark_sdk PRIVATE ${HITRACE_NDK_LIB})
  else()
    target_link_libraries(perfmark_sdk PRIVATE hitrace_ndk.z)
  endif()
endif()

if(ANDROID)
  # Support Android 15 16k page size.
  target_link_options(perfmark_sdk PRIVATE "-Wl,-z,max-page-size=16384")
endif()
