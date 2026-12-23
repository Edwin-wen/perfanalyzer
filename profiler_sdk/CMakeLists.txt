cmake_minimum_required(VERSION 3.16)

project(profiler_sdk VERSION 1.0.0 LANGUAGES CXX)

option(BUILD_SHARED_LIBS "Build profiler_sdk as a shared library" OFF)

include(GNUInstallDirs)
include(CMakePackageConfigHelpers)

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
        $<INSTALL_INTERFACE:${CMAKE_INSTALL_INCLUDEDIR}>)
target_compile_features(profiler_sdk PUBLIC cxx_std_17)
set_target_properties(profiler_sdk PROPERTIES
    POSITION_INDEPENDENT_CODE ON
    WINDOWS_EXPORT_ALL_SYMBOLS OFF)

if(BUILD_SHARED_LIBS)
    set_target_properties(profiler_sdk PROPERTIES
        VERSION ${PROJECT_VERSION}
        SOVERSION ${PROJECT_VERSION_MAJOR})
    target_compile_definitions(profiler_sdk
        PRIVATE PROFILER_SDK_BUILDING
        PUBLIC PROFILER_SDK_SHARED)
endif()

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

# 安装/打包布局：
#   include/profiler_sdk.h
#   lib/libprofiler_sdk.a | profiler_sdk.lib | libprofiler_sdk.so | libprofiler_sdk.dylib
#   bin/profiler_sdk.dll（Windows 动态库）
#   lib/cmake/profiler_sdk/*.cmake（供 find_package(profiler_sdk CONFIG) 使用）
set(PROFILER_SDK_INSTALL_CMAKEDIR
    "${CMAKE_INSTALL_LIBDIR}/cmake/profiler_sdk"
    CACHE STRING "Install directory for profiler_sdk CMake package files")

install(TARGETS profiler_sdk
    EXPORT profiler_sdkTargets
    ARCHIVE DESTINATION ${CMAKE_INSTALL_LIBDIR}
    LIBRARY DESTINATION ${CMAKE_INSTALL_LIBDIR}
    RUNTIME DESTINATION ${CMAKE_INSTALL_BINDIR}
    INCLUDES DESTINATION ${CMAKE_INSTALL_INCLUDEDIR})
install(DIRECTORY include/ DESTINATION ${CMAKE_INSTALL_INCLUDEDIR}
    FILES_MATCHING PATTERN "*.h")

configure_package_config_file(
    ${CMAKE_CURRENT_SOURCE_DIR}/cmake/profiler_sdkConfig.cmake.in
    ${CMAKE_CURRENT_BINARY_DIR}/profiler_sdkConfig.cmake
    INSTALL_DESTINATION ${PROFILER_SDK_INSTALL_CMAKEDIR})
write_basic_package_version_file(
    ${CMAKE_CURRENT_BINARY_DIR}/profiler_sdkConfigVersion.cmake
    VERSION ${PROJECT_VERSION}
    COMPATIBILITY SameMajorVersion)
install(EXPORT profiler_sdkTargets
    FILE profiler_sdkTargets.cmake
    NAMESPACE prof::
    DESTINATION ${PROFILER_SDK_INSTALL_CMAKEDIR})
install(FILES
    ${CMAKE_CURRENT_BINARY_DIR}/profiler_sdkConfig.cmake
    ${CMAKE_CURRENT_BINARY_DIR}/profiler_sdkConfigVersion.cmake
    DESTINATION ${PROFILER_SDK_INSTALL_CMAKEDIR})
