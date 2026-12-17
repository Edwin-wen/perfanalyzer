# Windows profiler_sdk 测试客户端

编译方式（在 Visual Studio x64 开发者命令行中）：

```bat
cl /nologo /std:c++17 /EHsc /MD /I ..\..\profiler_sdk\include main.cpp ^
   ..\..\profiler_sdk\src\profiler_core.cpp ^
   ..\..\profiler_sdk\src\backend_win_etw.cpp advapi32.lib /Fe:perfmark_client.exe
```

运行 `perfmark_client.exe` 前先启动 PerfAnalyzer 录制，或在 `cargo test --test recorder_e2e` 时通过环境变量
`PA_TEST_CLIENT=<绝对路径\perfmark_client.exe>` 进行真实 ETW 录制闭环测试。
