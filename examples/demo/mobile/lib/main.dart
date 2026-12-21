import 'dart:async';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter/scheduler.dart';
import 'package:perfmark_sdk/perfmark_sdk.dart';

const String kAppName = 'com.example.perfmark_mobile';
const int kStartupCookie = 0x1001;

void main() {
  WidgetsFlutterBinding.ensureInitialized();
  final startupWatch = Stopwatch()..start();

  // Initialize the native PerfMark SDK before the first frame so the startup
  // itself can be recorded by PerfAnalyzer (atrace / os_signpost / HiTrace).
  PerfMark.init(kAppName);
  PerfMark.beginAsyncSpan('App', 'Startup', kStartupCookie);

  // Capture real Flutter frame build/raster durations as counters.
  SchedulerBinding.instance.addTimingsCallback((List<FrameTiming> timings) {
    for (final timing in timings) {
      PerfMark.counter(
        'Render',
        'FrameBuildUs',
        timing.buildDuration.inMicroseconds,
      );
      PerfMark.counter(
        'Render',
        'FrameRasterUs',
        timing.rasterDuration.inMicroseconds,
      );
    }
  });

  PerfMark.traceSync('App', 'RunApp', () => runApp(const PerfMarkApp()));

  WidgetsBinding.instance.addPostFrameCallback((_) {
    PerfMark.endAsyncSpan('App', 'Startup', kStartupCookie);
    PerfMark.counter('App', 'StartupMs', startupWatch.elapsedMilliseconds);
    PerfMark.counter('Memory', 'RssMb', _rssMb());
  });
}

int _rssMb() => ProcessInfo.currentRss ~/ (1024 * 1024);

class PerfMarkApp extends StatelessWidget {
  const PerfMarkApp({super.key});

  @override
  Widget build(BuildContext context) {
    return MaterialApp(
      title: 'PerfMark Mobile',
      debugShowCheckedModeBanner: false,
      theme: ThemeData(
        useMaterial3: true,
        colorScheme: ColorScheme.fromSeed(seedColor: const Color(0xFF0B6E4F)),
      ),
      home: const HomePage(),
    );
  }
}

class HomePage extends StatefulWidget {
  const HomePage({super.key});

  @override
  State<HomePage> createState() => _HomePageState();
}

class _HomePageState extends State<HomePage>
    with SingleTickerProviderStateMixin {
  late final Ticker _ticker;
  final ValueNotifier<int> _frameNotifier = ValueNotifier<int>(0);
  Timer? _memoryTimer;
  int _frames = 0;
  int _parseResult = 0;
  bool _decoding = false;
  String _status = '启动自检中…';

  @override
  void initState() {
    super.initState();
    PerfMark.traceSync('UI', 'HomePageInit', () {
      _ticker = createTicker(_onTick)..start();
      _memoryTimer = Timer.periodic(const Duration(seconds: 1), (_) {
        PerfMark.counter('Memory', 'RssMb', _rssMb());
      });
      _loadSettings();
    });
    unawaited(_decodeWelcomeImage());
  }

  void _loadSettings() {
    PerfMark.traceSync('Startup', 'LoadSettings', () {
      // Simulate reading local settings so startup has a synchronous business
      // span in addition to the top-level App:Startup async span.
      _busyWait(const Duration(milliseconds: 12));
    });
  }

  Future<void> _decodeWelcomeImage() async {
    await Future<void>.delayed(const Duration(milliseconds: 300));
    if (!mounted) return;
    await PerfMark.traceAsync('Async', 'DecodeImage', () async {
      await Future<void>.delayed(const Duration(milliseconds: 120));
      _busyWait(const Duration(milliseconds: 40));
    });
    if (!mounted) return;
    setState(() => _status = '就绪：SDK 打点已开启');
  }

  void _onTick(Duration elapsed) {
    PerfMark.beginSpan('Render', 'PresentFrame');
    _frames++;
    PerfMark.endSpan();

    if (_frames % 15 == 0) {
      final gpuUs = 6000 + (_frames % 7) * 900;
      PerfMark.counter('GPU', 'FrameGpuTimeUs', gpuUs);
      PerfMark.counter('Render', 'FrameIndex', _frames);
    }
    _frameNotifier.value = _frames;
  }

  void _onParsePressed() {
    setState(() => _status = '解析大文档…');
    final result = PerfMark.traceSync('Parse', 'ParseLargeDocument', () {
      final watch = Stopwatch()..start();
      var checksum = 0;
      for (var i = 0; watch.elapsedMilliseconds < 150; i++) {
        checksum = (checksum * 31 + i) & 0x7fffffff;
      }
      return checksum;
    });
    PerfMark.counter('Parse', 'Checksum', result);
    setState(() {
      _parseResult = result;
      _status = '解析完成，checksum=$result';
    });
  }

  Future<void> _onDecodePressed() async {
    if (_decoding) return;
    setState(() {
      _decoding = true;
      _status = '异步解码图片…';
    });
    await PerfMark.traceAsync('Async', 'DecodeImage', () async {
      await Future<void>.delayed(const Duration(milliseconds: 180));
      _busyWait(const Duration(milliseconds: 60));
    });
    if (!mounted) return;
    setState(() {
      _decoding = false;
      _status = '异步解码完成';
    });
  }

  void _onJankPressed() {
    PerfMark.traceSync('Render', 'JankyFrame', () {
      _busyWait(const Duration(milliseconds: 120));
    });
    setState(() => _status = '已触发一次 120ms 卡顿帧');
  }

  @override
  void dispose() {
    _memoryTimer?.cancel();
    _ticker.dispose();
    _frameNotifier.dispose();
    PerfMark.shutdown();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final sdkReady = PerfMark.isAvailable && PerfMark.isEnabled;
    return Scaffold(
      appBar: AppBar(
        title: const Text('PerfMark Mobile'),
        backgroundColor: Theme.of(context).colorScheme.inversePrimary,
      ),
      body: ListView(
        padding: const EdgeInsets.all(20),
        children: [
          Card(
            child: Padding(
              padding: const EdgeInsets.all(16),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Text(
                    'profiler_sdk 打点状态',
                    style: Theme.of(context).textTheme.titleMedium,
                  ),
                  const SizedBox(height: 8),
                  Row(
                    children: [
                      Icon(
                        sdkReady ? Icons.check_circle : Icons.error_outline,
                        color: sdkReady ? Colors.green : Colors.red,
                      ),
                      const SizedBox(width: 8),
                      Expanded(
                        child: Text(
                          sdkReady
                              ? '已启用（$kAppName）'
                              : '不可用：${PerfMark.loadError ?? "SDK 未初始化"}',
                        ),
                      ),
                    ],
                  ),
                  const SizedBox(height: 8),
                  Text(_status),
                  if (_parseResult != 0)
                    Text('最近解析 checksum：$_parseResult'),
                ],
              ),
            ),
          ),
          const SizedBox(height: 12),
          Center(
            child: ValueListenableBuilder<int>(
              valueListenable: _frameNotifier,
              builder: (context, frame, _) {
                return Transform.rotate(
                  angle: frame * 0.04,
                  child: Container(
                    width: 84,
                    height: 84,
                    decoration: BoxDecoration(
                      borderRadius: BorderRadius.circular(18),
                      gradient: const LinearGradient(
                        colors: [Color(0xFF0B6E4F), Color(0xFF5BC0EB)],
                      ),
                    ),
                    child: const Icon(
                      Icons.speed,
                      size: 42,
                      color: Colors.white,
                    ),
                  ),
                );
              },
            ),
          ),
          const SizedBox(height: 20),
          FilledButton.icon(
            onPressed: _onParsePressed,
            icon: const Icon(Icons.description),
            label: const Text('解析大文档（Parse:ParseLargeDocument）'),
          ),
          const SizedBox(height: 8),
          FilledButton.icon(
            onPressed: _decoding ? null : _onDecodePressed,
            icon: const Icon(Icons.image),
            label: const Text('异步解码图片（Async:DecodeImage）'),
          ),
          const SizedBox(height: 8),
          OutlinedButton.icon(
            onPressed: _onJankPressed,
            icon: const Icon(Icons.warning_amber),
            label: const Text('触发卡顿帧（Render:JankyFrame）'),
          ),
          const SizedBox(height: 20),
          Text(
            '自动打点：每帧 Render:PresentFrame、帧耗时 Counter、'
            '每秒 Memory:RssMb，以及启动阶段的 App:Startup / UI:HomePageInit。',
            style: Theme.of(context).textTheme.bodySmall,
          ),
        ],
      ),
    );
  }
}

void _busyWait(Duration duration) {
  final watch = Stopwatch()..start();
  var acc = 0.0;
  while (watch.elapsed < duration) {
    for (var i = 0; i < 2000; i++) {
      acc += (i % 7) * 0.001;
    }
  }
  if (acc < 0) {
    // Never true; keeps the loop from being optimized away in AOT builds.
    debugPrint('$acc');
  }
}
