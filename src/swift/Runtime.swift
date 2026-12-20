import Foundation
import Dispatch
#if os(Windows)
import WinSDK
import ucrt
#elseif canImport(Darwin)
import Darwin
#else
import Glibc
#endif

private enum __FA_RUNTIME__ {
    struct Timing: Encodable {
        var calls: UInt64 = 0
        var own: UInt64 = 0
        var total: UInt64 = 0
    }

    struct Snapshot: Encodable {
        var functions: [Int: Timing] = [:]
        var calls: UInt64 = 0
        var skipped: UInt64 = 0
        var nanos: UInt64 = 0
        var cases: [String] = []
    }

    final class Trace: @unchecked Sendable {
        let lock = NSLock()
        let url = ProcessInfo.processInfo.environment["FAST_ANYTHING_SWIFT_TRACE"]
            .map { URL(fileURLWithPath: $0).appendingPathComponent("__FA_TRACE_FILE__") }
        let limit = ProcessInfo.processInfo.environment["FAST_ANYTHING_SWIFT_SAMPLES"]
            .flatMap { Int($0) } ?? 500
        var snapshot = Snapshot()
        var lastSaved: UInt64 = 0

        func save() {
            guard let url, let data = try? JSONEncoder().encode(snapshot) else { return }
            try? data.write(to: url, options: .atomic)
        }

        func change(at now: UInt64, _ edit: (inout Snapshot) -> Void) {
            guard url != nil else { return }
            lock.lock()
            defer { lock.unlock() }
            edit(&snapshot)
            if now - min(now, lastSaved) >= 100_000_000 {
                lastSaved = now
                save()
            }
        }
    }

    static let trace = Trace()
    static let installExitHandler: Void = {
        _ = atexit {
            __FA_RUNTIME__.trace.lock.lock()
            defer { __FA_RUNTIME__.trace.lock.unlock() }
            __FA_RUNTIME__.trace.save()
        }
    }()

    static func profile<T>(_ index: Int, _ run: () -> T) -> T {
        _ = installExitHandler
        // Kept per thread as plain numbers keyed by Int, so the copy of this runtime in every
        // instrumented file sees the same ones (a class declared here is another type in each
        // file), and they come back out of the dictionary on swift-corelibs (an NSMutableDictionary
        // does not).
        // `accountedKey`: the time of the calls that finished so far; each adds only its own time, so
        // what grew while a call ran is its callees' time. `index`: how many calls of that function run.
        let frames = Thread.current.threadDictionary
        let accountedKey = -1
        let running = frames[index] as? Int ?? 0
        frames[index] = running + 1
        let accountedBefore = frames[accountedKey] as? UInt64 ?? 0
        let start = DispatchTime.now().uptimeNanoseconds
        let result = run()
        let end = DispatchTime.now().uptimeNanoseconds
        let total = end - start
        let childTime = (frames[accountedKey] as? UInt64 ?? 0) &- accountedBefore
        let own = total - min(total, childTime)
        frames[accountedKey] = accountedBefore &+ childTime &+ own
        let outermost = running == 0
        if outermost {
            frames.removeObject(forKey: index)
        } else {
            frames[index] = running
        }
        trace.change(at: end) { snapshot in
            snapshot.functions[index, default: Timing()].calls &+= 1
            snapshot.functions[index, default: Timing()].own &+= own
            // a recursive function's total is the outermost call's: the inner ones are inside it
            if outermost { snapshot.functions[index, default: Timing()].total &+= total }
        }
        return result
    }

    static func record<T>(_ args: [Any], _ run: () -> T) -> T {
        _ = installExitHandler
        let start = DispatchTime.now().uptimeNanoseconds
        let result = run()
        let end = DispatchTime.now().uptimeNanoseconds
        trace.change(at: end) { snapshot in
            snapshot.calls &+= 1
            snapshot.nanos &+= end - start
            guard snapshot.cases.count < trace.limit else { return }
            let row: [String: Any] = ["args": args, "result": result]
            if JSONSerialization.isValidJSONObject(row),
               let bytes = try? JSONSerialization.data(withJSONObject: row) {
                snapshot.cases.append(String(decoding: bytes, as: UTF8.self))
            } else {
                snapshot.skipped &+= 1
            }
        }
        return result
    }

    typealias Call = @convention(c) (UnsafePointer<UInt8>?, Int, UnsafeMutablePointer<Int>?) -> UnsafeMutablePointer<UInt8>?
    typealias Free = @convention(c) (UnsafeMutablePointer<UInt8>?, Int) -> Void

    private struct Reply<T: Decodable>: Decodable {
        let ok: T
    }

    final class Bridge: @unchecked Sendable {
        let call: Call
        let free: Free

        init?(_ path: String) {
            if ProcessInfo.processInfo.environment["FAST_ANYTHING_DISABLE"] != nil { return nil }
            #if os(Windows)
            let wide = Array(path.utf16) + [0]
            guard let library = wide.withUnsafeBufferPointer({ LoadLibraryW($0.baseAddress) }) else { return nil }
            guard let callAddress = GetProcAddress(library, "fa_call"),
                  let freeAddress = GetProcAddress(library, "fa_free") else {
                _ = FreeLibrary(library)
                return nil
            }
            #else
            guard let library = dlopen(path, RTLD_NOW | RTLD_LOCAL) else { return nil }
            guard let callAddress = dlsym(library, "fa_call"),
                  let freeAddress = dlsym(library, "fa_free") else {
                dlclose(library)
                return nil
            }
            #endif
            call = unsafeBitCast(callAddress, to: Call.self)
            free = unsafeBitCast(freeAddress, to: Free.self)
        }

        func run<T: Decodable>(_ args: [Any], as type: T.Type) -> T? {
            guard let input = try? JSONSerialization.data(withJSONObject: args) else { return nil }
            var count = 0
            guard let bytes = input.withUnsafeBytes({ view in
                call(view.bindMemory(to: UInt8.self).baseAddress, input.count, &count)
            }) else { return nil }
            defer { free(bytes, count) }
            return (try? JSONDecoder().decode(Reply<T>.self, from: Data(bytes: bytes, count: count)))?.ok
        }
    }
}
