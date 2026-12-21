#
# To learn more about a Podspec see http://guides.cocoapods.org/syntax/podspec.html.
# Run `pod lib lint perfmark_sdk.podspec` to validate before publishing.
#
Pod::Spec.new do |s|
  s.name             = 'perfmark_sdk'
  s.version          = '1.0.0'
  s.summary          = 'Flutter FFI bridge to the profiler_sdk native tracing SDK.'
  s.description      = <<-DESC
Wraps the repository's single-source profiler_sdk (os_signpost on Apple
platforms) behind a small C ABI for dart:ffi.
                       DESC
  s.homepage         = 'http://example.com'
  s.license          = { :file => '../LICENSE' }
  s.author           = { 'PerfAnalyzer' => 'perfanalyzer@example.com' }

  # This will ensure the source files in Classes/ are included in the native
  # builds of apps using this FFI plugin. Podspec does not support relative
  # paths, so Classes contains a forwarder C file that relatively imports
  # `../src/*` so that the C sources can be shared among all target platforms.
  s.source           = { :path => '.' }
  s.source_files = 'Classes/**/*'
  s.dependency 'Flutter'
  s.platform = :ios, '13.0'

  # Flutter.framework does not contain a i386 slice.
  s.pod_target_xcconfig = {
    'DEFINES_MODULE' => 'YES',
    'CLANG_CXX_LANGUAGE_STANDARD' => 'c++17',
    # PODS_TARGET_SRCROOT points through ios/Pods/../.symlinks/plugins/...;
    # Xcode normalizes that path lexically (without following the symlink),
    # so eight `..` segments are needed to reach the repository root.
    'HEADER_SEARCH_PATHS' => '"$(PODS_TARGET_SRCROOT)/../../../../../../../../profiler_sdk/include"',
    'EXCLUDED_ARCHS[sdk=iphonesimulator*]' => 'i386'
  }
  s.frameworks = 'Foundation'
  s.swift_version = '5.0'
end
