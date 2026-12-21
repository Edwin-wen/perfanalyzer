/// Dart FFI binding for the repository's `profiler_sdk` (PerfMark).
///
/// Android calls `ATrace_beginSection` / `ATrace_endSection`,
/// iOS calls `os_signpost`, and HarmonyOS calls `OH_HiTrace_*` underneath the
/// same C ABI, so the Flutter app records `[Category] Name` spans on all three
/// mobile platforms.
library;

import 'dart:async';
import 'dart:ffi';
import 'dart:io';

import 'package:ffi/ffi.dart' as ffi_util;

/// PerfAnalyzer / PerfMark API for Flutter.
///
/// All methods are cheap no-ops when the SDK is not initialized or disabled.
class PerfMark {
  PerfMark._();

  static _NativeBindings? _bindings;
  static Object? _loadError;
  static bool _loadAttempted = false;
  static int _nextCookie = 0x1000;

  /// Whether the native library loaded successfully.
  static bool get isAvailable => _ensureLoaded() && _bindings != null;

  /// Load error (null when available).
  static Object? get loadError => _loadError;

  static bool _ensureLoaded() {
    if (_loadAttempted) {
      return _bindings != null;
    }
    _loadAttempted = true;
    try {
      _bindings = _NativeBindings(_openLibrary());
    } catch (error) {
      _loadError = error;
      _bindings = null;
    }
    return _bindings != null;
  }

  static DynamicLibrary _openLibrary() {
    if (Platform.isIOS || Platform.isMacOS) {
      // CocoaPods with use_frameworks! produces perfmark_sdk.framework.
      return DynamicLibrary.open('perfmark_sdk.framework/perfmark_sdk');
    }
    if (Platform.isAndroid ||
        Platform.isLinux ||
        Platform.operatingSystem == 'ohos') {
      return DynamicLibrary.open('libperfmark_sdk.so');
    }
    throw UnsupportedError(
      'PerfMark FFI is not supported on ${Platform.operatingSystem}',
    );
  }

  /// Initialize the SDK and enable tracing.
  static void init(String appName) {
    if (!_ensureLoaded()) return;
    final name = appName.toNativeUtf8();
    try {
      _bindings!.init(name);
    } finally {
      ffi_util.malloc.free(name);
    }
  }

  /// Disable tracing and unregister the platform provider.
  static void shutdown() {
    if (!_ensureLoaded()) return;
    _bindings!.shutdown();
  }

  /// Dynamically enable/disable tracing at runtime.
  static void setEnabled(bool enabled) {
    if (!_ensureLoaded()) return;
    _bindings!.setEnabled(enabled ? 1 : 0);
  }

  /// Whether tracing is currently enabled.
  static bool get isEnabled {
    if (!_ensureLoaded()) return false;
    return _bindings!.isEnabled() != 0;
  }

  /// Begin a synchronous span on the current thread.
  static void beginSpan(String category, String name) {
    if (!_ensureLoaded() || !isEnabled) return;
    final cat = category.toNativeUtf8();
    final label = name.toNativeUtf8();
    try {
      _bindings!.beginSpan(cat, label);
    } finally {
      ffi_util.malloc.free(cat);
      ffi_util.malloc.free(label);
    }
  }

  /// End the innermost synchronous span on the current thread.
  static void endSpan() {
    if (!_ensureLoaded() || !isEnabled) return;
    _bindings!.endSpan();
  }

  /// Emit a synchronous span around [action]. Always closes the span.
  static T traceSync<T>(String category, String name, T Function() action) {
    beginSpan(category, name);
    try {
      return action();
    } finally {
      endSpan();
    }
  }

  /// Emit an asynchronous span around [action] using a fresh cookie.
  static Future<T> traceAsync<T>(
    String category,
    String name,
    Future<T> Function() action,
  ) async {
    final cookie = _nextCookie++;
    beginAsyncSpan(category, name, cookie);
    try {
      return await action();
    } finally {
      endAsyncSpan(category, name, cookie);
    }
  }

  /// Begin an asynchronous span identified by [cookie] across threads.
  static void beginAsyncSpan(String category, String name, int cookie) {
    if (!_ensureLoaded() || !isEnabled) return;
    final cat = category.toNativeUtf8();
    final label = name.toNativeUtf8();
    try {
      _bindings!.beginAsyncSpan(cat, label, cookie);
    } finally {
      ffi_util.malloc.free(cat);
      ffi_util.malloc.free(label);
    }
  }

  /// End an asynchronous span identified by [cookie].
  static void endAsyncSpan(String category, String name, int cookie) {
    if (!_ensureLoaded() || !isEnabled) return;
    final cat = category.toNativeUtf8();
    final label = name.toNativeUtf8();
    try {
      _bindings!.endAsyncSpan(cat, label, cookie);
    } finally {
      ffi_util.malloc.free(cat);
      ffi_util.malloc.free(label);
    }
  }

  /// Emit a counter value for [category]/[name].
  static void counter(String category, String name, int value) {
    if (!_ensureLoaded() || !isEnabled) return;
    final cat = category.toNativeUtf8();
    final label = name.toNativeUtf8();
    try {
      _bindings!.counter(cat, label, value);
    } finally {
      ffi_util.malloc.free(cat);
      ffi_util.malloc.free(label);
    }
  }
}

class _NativeBindings {
  _NativeBindings(this._lib) {
    _init = _lib.lookupFunction<
        Void Function(Pointer<ffi_util.Utf8>),
        void Function(Pointer<ffi_util.Utf8>)>('perfmark_sdk_init');
    _shutdown = _lib.lookupFunction<Void Function(), void Function()>(
      'perfmark_sdk_shutdown',
    );
    _setEnabled = _lib.lookupFunction<Void Function(Int32), void Function(int)>(
      'perfmark_sdk_set_enabled',
    );
    _isEnabled = _lib.lookupFunction<Int32 Function(), int Function()>(
      'perfmark_sdk_is_enabled',
    );
    _beginSpan = _lib.lookupFunction<
        Void Function(Pointer<ffi_util.Utf8>, Pointer<ffi_util.Utf8>),
        void Function(Pointer<ffi_util.Utf8>, Pointer<ffi_util.Utf8>)>(
      'perfmark_sdk_begin_span',
    );
    _endSpan = _lib.lookupFunction<Void Function(), void Function()>(
      'perfmark_sdk_end_span',
    );
    _beginAsyncSpan = _lib.lookupFunction<
        Void Function(Pointer<ffi_util.Utf8>, Pointer<ffi_util.Utf8>, Uint64),
        void Function(
            Pointer<ffi_util.Utf8>, Pointer<ffi_util.Utf8>, int)>(
      'perfmark_sdk_begin_async_span',
    );
    _endAsyncSpan = _lib.lookupFunction<
        Void Function(Pointer<ffi_util.Utf8>, Pointer<ffi_util.Utf8>, Uint64),
        void Function(
            Pointer<ffi_util.Utf8>, Pointer<ffi_util.Utf8>, int)>(
      'perfmark_sdk_end_async_span',
    );
    _counter = _lib.lookupFunction<
        Void Function(
            Pointer<ffi_util.Utf8>, Pointer<ffi_util.Utf8>, Int64),
        void Function(
            Pointer<ffi_util.Utf8>, Pointer<ffi_util.Utf8>, int)>(
      'perfmark_sdk_counter',
    );
  }

  final DynamicLibrary _lib;

  late final void Function(Pointer<ffi_util.Utf8>) _init;
  late final void Function() _shutdown;
  late final void Function(int) _setEnabled;
  late final int Function() _isEnabled;
  late final void Function(Pointer<ffi_util.Utf8>, Pointer<ffi_util.Utf8>)
      _beginSpan;
  late final void Function() _endSpan;
  late final void Function(
      Pointer<ffi_util.Utf8>, Pointer<ffi_util.Utf8>, int) _beginAsyncSpan;
  late final void Function(
      Pointer<ffi_util.Utf8>, Pointer<ffi_util.Utf8>, int) _endAsyncSpan;
  late final void Function(
      Pointer<ffi_util.Utf8>, Pointer<ffi_util.Utf8>, int) _counter;

  void init(Pointer<ffi_util.Utf8> appName) => _init(appName);
  void shutdown() => _shutdown();
  void setEnabled(int enabled) => _setEnabled(enabled);
  int isEnabled() => _isEnabled();
  void beginSpan(Pointer<ffi_util.Utf8> category, Pointer<ffi_util.Utf8> name) =>
      _beginSpan(category, name);
  void endSpan() => _endSpan();
  void beginAsyncSpan(
    Pointer<ffi_util.Utf8> category,
    Pointer<ffi_util.Utf8> name,
    int cookie,
  ) =>
      _beginAsyncSpan(category, name, cookie);
  void endAsyncSpan(
    Pointer<ffi_util.Utf8> category,
    Pointer<ffi_util.Utf8> name,
    int cookie,
  ) =>
      _endAsyncSpan(category, name, cookie);
  void counter(
    Pointer<ffi_util.Utf8> category,
    Pointer<ffi_util.Utf8> name,
    int value,
  ) =>
      _counter(category, name, value);
}
