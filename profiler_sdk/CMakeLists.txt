cmake_minimum_required(VERSION 3.16)

project(profiler_sdk VERSION 1.0.0 LANGUAGES CXX)

# 按目标平台选择唯一后端；库类型遵循 BUILD_SHARED_LIBS（默认静态库）。
set(PROFILER_SDK_IS_OHOS FALSE)
set(PROFILER_SDK_SOURCES src/profiler_core.cpp)

if(ANDROID)
    list(APPEND PROFILER_SDK_SOURCES src/backend_android.cpp)
elseif(APPLE)
    enable_language(OBJCXX)
    list(APPEND PROFILER_SDK_SOURCES src/backend_apple.mm)
elseif(WIN32)
    list(APPEND PROFILER_SDK_SOURCES src/backend_win_etw.cpp)
elseif(CMAKE_SYSTEM_NAME MATCHES "^(OHOS|HarmonyOS|OpenHarmony)$"
       OR (DEFINED OHOS AND OHOS))
    set(PROFILER_SDK_IS_OHOS TRUE)
    list(APPEND PROFILER_SDK_SOURCES src/backend_harmony.cpp)
else()
    list(APPEND PROFILER_SDK_SOURCES src/backend_linux.cpp)
endif()

add_library(profiler_sdk ${PROFILER_SDK_SOURCES})
add_library(prof::profiler_sdk ALIAS profiler_sdk)

target_include_directories(profiler_sdk
    PUBLIC
        $<BUILD_INTERFACE:${CMAKE_CURRENT_SOURCE_DIR}/include>
        $<INSTALL_INTERFACE:include>)
target_compile_features(profiler_sdk PUBLIC cxx_std_17)

find_package(Threads REQUIRED)
target_link_libraries(profiler_sdk PRIVATE Threads::Threads)

if(CMAKE_DL_LIBS)
    target_link_libraries(profiler_sdk PRIVATE ${CMAKE_DL_LIBS})
endif()

if(WIN32 AND NOT ANDROID)
    # TraceLogging (ETW) 依赖 advapi32。
    target_link_libraries(profiler_sdk PRIVATE advapi32)
endif()

if(PROFILER_SDK_IS_OHOS)
    set(PROFILER_SDK_HITRACE_LIB "libhitrace_ndk.z.so"
        CACHE STRING "HarmonyOS HiTrace NDK library to link against")
    target_link_libraries(profiler_sdk PUBLIC ${PROFILER_SDK_HITRACE_LIB})
endif()

include(GNUInstallDirs)
install(TARGETS profiler_sdk
    ARCHIVE DESTINATION ${CMAKE_INSTALL_LIBDIR}
    LIBRARY DESTINATION ${CMAKE_INSTALL_LIBDIR}
    RUNTIME DESTINATION ${CMAKE_INSTALL_BINDIR})
install(DIRECTORY include/ DESTINATION ${CMAKE_INSTALL_INCLUDEDIR})
