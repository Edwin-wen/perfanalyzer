{
  "targets": [
    {
      "target_name": "profiler_node",
      "sources": [
        "native/profiler_node.cc",
        "../../../profiler_sdk/src/profiler_core.cpp"
      ],
      "include_dirs": [
        "../../../profiler_sdk/include",
        "../../../profiler_sdk/src"
      ],
      "defines": [ "NAPI_VERSION=8" ],
      "conditions": [
        ["OS=='linux'", {
          "sources": [ "../../../profiler_sdk/src/backend_linux.cpp" ],
          "libraries": [ "-lpthread", "-ldl" ],
          "cflags_cc": [ "-std=c++17" ]
        }],
        ["OS=='mac'", {
          "sources": [ "../../../profiler_sdk/src/backend_apple.mm" ],
          "xcode_settings": {
            "CLANG_CXX_LANGUAGE_STANDARD": "c++17",
            "CLANG_CXX_LIBRARY": "libc++",
            "MACOSX_DEPLOYMENT_TARGET": "10.15"
          }
        }],
        ["OS=='win'", {
          "sources": [ "../../../profiler_sdk/src/backend_win_etw.cpp" ],
          "libraries": [ "advapi32.lib" ],
          "msvs_settings": {
            "VCCLCompilerTool": {
              "AdditionalOptions": [ "/std:c++17" ]
            }
          }
        }]
      ]
    }
  ]
}
