import Foundation
import HearthFFI

/// The Rust side (crates/hearth-ffi): the IRC engine and Hearth's client state.
/// Every call is JSON in, JSON out; `onChange` fires (on any thread) when there is something new to read.
final class Bridge: @unchecked Sendable {
    private var handle: OpaquePointer?
    private let onChange: @Sendable () -> Void

    struct OpenError: Error, CustomStringConvertible {
        let description: String
    }

    init(options: [String: Any], onChange: @escaping @Sendable () -> Void) throws {
        self.onChange = onChange
        let json = String(data: try JSONSerialization.data(withJSONObject: options), encoding: .utf8) ?? "{}"
        var error: UnsafeMutablePointer<CChar>?
        let ctx = Unmanaged.passUnretained(self).toOpaque()
        let h = hearth_open(json, ctx, { ctx in
            guard let ctx else { return }
            Unmanaged<Bridge>.fromOpaque(ctx).takeUnretainedValue().onChange()
        }, &error)
        if let error {
            let message = String(cString: error)
            hearth_free(error)
            throw OpenError(description: message)
        }
        handle = h
    }

    deinit {
        if let handle { hearth_close(handle) }
    }

    /// Run one call and return its raw JSON answer.
    @discardableResult
    func callData(_ request: [String: Any]) -> Data {
        guard let handle, let body = try? JSONSerialization.data(withJSONObject: request),
              let text = String(data: body, encoding: .utf8) else { return Data("null".utf8) }
        guard let out = hearth_call(handle, text) else { return Data("null".utf8) }
        defer { hearth_free(out) }
        return Data(bytes: out, count: strlen(out))
    }

    /// Run one call and decode its answer.
    func call<T: Decodable>(_ request: [String: Any], as type: T.Type) -> T? {
        let data = callData(request)
        do {
            return try JSONDecoder().decode(T.self, from: data)
        } catch {
            #if DEBUG
            print("hearth: couldn't decode \(request["op"] ?? "?"): \(error)")
            #endif
            return nil
        }
    }

    /// Run one call and return its answer as a dictionary (for small replies).
    @discardableResult
    func call(_ request: [String: Any]) -> [String: Any] {
        let data = callData(request)
        return (try? JSONSerialization.jsonObject(with: data)) as? [String: Any] ?? [:]
    }
}
