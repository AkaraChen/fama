import 'dart:convert';
import 'dart:ffi';
import 'dart:io' show Platform;
import 'dart:isolate';

import 'package:dart_style/dart_style.dart';
import 'package:dartc/interop.dart';

@Native<Pointer<Uint8> Function(IntPtr)>(symbol: 'malloc')
external Pointer<Uint8> _malloc(int size);

/// Slot status codes written to `outStatuses[i]` by [famaDartFormatBatch].
const int _statusFormatted = 0;
const int _statusError = 1;
const int _statusUnchanged = 2;

/// Decode a non-null-terminated UTF-8 byte buffer from C into a Dart [String].
String _decodeUtf8(Pointer<Uint8> ptr, int len) {
  if (len <= 0 || ptr == nullptr) return '';
  return utf8.decode(ptr.asTypedList(len), allowMalformed: false);
}

/// Encode [text] as UTF-8 into a freshly `malloc`'d buffer, writing the pointer
/// and byte length to [outPtr] and [outLen].
///
/// For empty strings, writes `nullptr` and `0` without calling `malloc`.
/// Returns `true` on success, or `false` if `malloc` returned `nullptr`.
bool _writeUtf8Out(
  String text,
  Pointer<Pointer<Uint8>> outPtr,
  Pointer<IntPtr> outLen,
) {
  final bytes = utf8.encode(text);
  final len = bytes.length;
  if (len == 0) {
    outPtr.value = nullptr;
    outLen.value = 0;
    return true;
  }
  final buf = _malloc(len);
  if (buf == nullptr) {
    outPtr.value = nullptr;
    outLen.value = 0;
    return false;
  }
  buf.asTypedList(len).setAll(0, bytes);
  outPtr.value = buf;
  outLen.value = len;
  return true;
}

DartFormatter _makeFormatter(int pageWidth, int useCrlf) {
  return DartFormatter(
    languageVersion: DartFormatter.latestLanguageVersion,
    pageWidth: pageWidth > 0 ? pageWidth : DartFormatter.defaultPageWidth,
    lineEnding: useCrlf != 0 ? '\r\n' : '\n',
  );
}

/// Format a single Dart source buffer.
///
/// Returns `0` on success (with `outPtr`/`outLen` set to a `malloc`'d UTF-8
/// buffer containing the formatted output, or `nullptr`/`0` for empty output)
/// and `1` on error (with `outPtr`/`outLen` set to a `malloc`'d UTF-8 error
/// message). Callers must free non-null `outPtr` via `free()`.
@Export<
  Int64 Function(
    Pointer<Uint8>,
    IntPtr,
    Int64,
    Int64,
    Pointer<Pointer<Uint8>>,
    Pointer<IntPtr>,
  )
>(symbol: 'fama_dart_format')
int famaDartFormat(
  Pointer<Uint8> srcPtr,
  int srcLen,
  int pageWidth,
  int useCrlf,
  Pointer<Pointer<Uint8>> outPtr,
  Pointer<IntPtr> outLen,
) {
  try {
    final source = _decodeUtf8(srcPtr, srcLen);
    final formatter = _makeFormatter(pageWidth, useCrlf);
    final formatted = formatter.format(source);
    if (!_writeUtf8Out(formatted, outPtr, outLen)) {
      return 1;
    }
    return 0;
  } catch (e) {
    _writeUtf8Out(e.toString(), outPtr, outLen);
    return 1;
  }
}

/// Format all slot indices in [bucket], writing directly to each slot's
/// disjoint output entries (`outPtrs[idx]`, `outLens[idx]`, `outStatuses[idx]`).
void _formatBucket(
  List<int> bucket,
  int srcPtrsAddr,
  int srcLensAddr,
  int pageWidth,
  int useCrlf,
  int outPtrsAddr,
  int outLensAddr,
  int outStatusesAddr,
) {
  final srcPtrs = Pointer<Pointer<Uint8>>.fromAddress(srcPtrsAddr);
  final srcLens = Pointer<IntPtr>.fromAddress(srcLensAddr);
  final outPtrs = Pointer<Pointer<Uint8>>.fromAddress(outPtrsAddr);
  final outLens = Pointer<IntPtr>.fromAddress(outLensAddr);
  final outStatuses = Pointer<Uint8>.fromAddress(outStatusesAddr);

  final formatter = _makeFormatter(pageWidth, useCrlf);

  for (final idx in bucket) {
    final slotOutPtr = outPtrs + idx;
    final slotOutLen = outLens + idx;
    try {
      final source = _decodeUtf8(srcPtrs[idx], srcLens[idx]);
      final formatted = formatter.format(source);
      if (formatted == source) {
        slotOutPtr.value = nullptr;
        slotOutLen.value = 0;
        outStatuses[idx] = _statusUnchanged;
      } else if (_writeUtf8Out(formatted, slotOutPtr, slotOutLen)) {
        outStatuses[idx] = _statusFormatted;
      } else {
        outStatuses[idx] = _statusError;
      }
    } catch (e) {
      _writeUtf8Out(e.toString(), slotOutPtr, slotOutLen);
      outStatuses[idx] = _statusError;
    }
  }
}

void _markBucketError(
  List<int> bucket,
  int outPtrsAddr,
  int outLensAddr,
  int outStatusesAddr,
  String message,
) {
  final outPtrs = Pointer<Pointer<Uint8>>.fromAddress(outPtrsAddr);
  final outLens = Pointer<IntPtr>.fromAddress(outLensAddr);
  final outStatuses = Pointer<Uint8>.fromAddress(outStatusesAddr);

  for (final idx in bucket) {
    _writeUtf8Out(message, outPtrs + idx, outLens + idx);
    outStatuses[idx] = _statusError;
  }
}

/// Format a batch of Dart source buffers in parallel across `Isolate.run`
/// workers (up to `Platform.numberOfProcessors`), with greedy LPT load
/// balancing and strict per-slot error isolation.
///
/// For `count <= 1`, formats directly on the calling isolate with zero isolate
/// spawn overhead. For `count > 1`, spawns worker isolates whose completion is
/// drained by dartc's `@Export` `_leave()` event loop before returning to C.
///
/// Per-slot status in `outStatuses[i]`:
/// - `0`: formatted output written to `outPtrs[i]` / `outLens[i]` (caller frees)
/// - `1`: error message written to `outPtrs[i]` / `outLens[i]` (caller frees)
/// - `2`: unchanged (`outPtrs[i] == nullptr`, `outLens[i] == 0`)
///
/// Returns `0` once all work is scheduled (and drained on return).
@Export<
  Int64 Function(
    Pointer<Pointer<Uint8>>,
    Pointer<IntPtr>,
    IntPtr,
    Int64,
    Int64,
    Pointer<Pointer<Uint8>>,
    Pointer<IntPtr>,
    Pointer<Uint8>,
  )
>(symbol: 'fama_dart_format_batch')
int famaDartFormatBatch(
  Pointer<Pointer<Uint8>> srcPtrs,
  Pointer<IntPtr> srcLens,
  int count,
  int pageWidth,
  int useCrlf,
  Pointer<Pointer<Uint8>> outPtrs,
  Pointer<IntPtr> outLens,
  Pointer<Uint8> outStatuses,
) {
  if (count <= 0) return 0;

  final srcPtrsAddr = srcPtrs.address;
  final srcLensAddr = srcLens.address;
  final outPtrsAddr = outPtrs.address;
  final outLensAddr = outLens.address;
  final outStatusesAddr = outStatuses.address;

  // Single-file fast path: zero isolate spawn overhead.
  if (count == 1) {
    _formatBucket(
      const [0],
      srcPtrsAddr,
      srcLensAddr,
      pageWidth,
      useCrlf,
      outPtrsAddr,
      outLensAddr,
      outStatusesAddr,
    );
    return 0;
  }

  var maxWorkers = Platform.numberOfProcessors;
  if (maxWorkers < 1) maxWorkers = 1;
  final workerCount = count < maxWorkers ? count : maxWorkers;

  if (workerCount == 1) {
    final all = List<int>.generate(count, (i) => i);
    _formatBucket(
      all,
      srcPtrsAddr,
      srcLensAddr,
      pageWidth,
      useCrlf,
      outPtrsAddr,
      outLensAddr,
      outStatusesAddr,
    );
    return 0;
  }

  // Greedy LPT (Longest Processing Time first) assignment by byte length so
  // large files start immediately on separate OS threads.
  final order = List<int>.generate(count, (i) => i);
  order.sort((a, b) => srcLens[b].compareTo(srcLens[a]));

  final buckets = List<List<int>>.generate(workerCount, (_) => <int>[]);
  final loads = List<int>.filled(workerCount, 0);
  for (final idx in order) {
    var best = 0;
    var bestLoad = loads[0];
    for (var w = 1; w < workerCount; w++) {
      if (loads[w] < bestLoad) {
        best = w;
        bestLoad = loads[w];
      }
    }
    buckets[best].add(idx);
    loads[best] += srcLens[idx] + 1;
  }

  // Fan out each bucket to an OS-thread isolate. Each isolate owns its own
  // heap (released cleanly on exit) and writes only to its disjoint indices.
  // dartc's `@Export` `_leave()` drains the event loop until all `Isolate.run`
  // futures complete before unlocking and returning to C.
  for (final bucket in buckets) {
    if (bucket.isEmpty) continue;
    Isolate.run<void>(() {
      _formatBucket(
        bucket,
        srcPtrsAddr,
        srcLensAddr,
        pageWidth,
        useCrlf,
        outPtrsAddr,
        outLensAddr,
        outStatusesAddr,
      );
    }).catchError((Object e) {
      _markBucketError(
        bucket,
        outPtrsAddr,
        outLensAddr,
        outStatusesAddr,
        'dart worker isolate failed: $e',
      );
    });
  }

  return 0;
}
