// This is a basic Flutter widget test.
//
// To perform an interaction with a widget in your test, use the WidgetTester
// utility in the flutter_test package. For example, you can send tap and scroll
// gestures. You can also use WidgetTester to find child widgets in the widget
// tree, read text, and verify that the values of widget properties are correct.

import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';

import 'package:perfmark_mobile/main.dart';

void main() {
  testWidgets('PerfMark mobile home renders', (WidgetTester tester) async {
    await tester.pumpWidget(const PerfMarkApp());
    expect(find.text('PerfMark Mobile'), findsOneWidget);
    expect(find.textContaining('profiler_sdk'), findsOneWidget);

    // Dispose the page so its ticker/timer are cancelled, then drain the
    // startup prefetch timer.
    await tester.pumpWidget(const SizedBox.shrink());
    await tester.pump(const Duration(milliseconds: 500));
  });
}
