import SwiftUI

/// The fleet's current toast at the bottom of the window. A success is gone after a few
/// seconds; a failure stays until dismissed, and a tap shows its whole error.
struct ToastView: View {
    let fleet: Fleet
    @State private var details: Toast?

    var body: some View {
        ZStack {
            if let toast = fleet.toast {
                // Hugs its text, up to 520 pt; a longer headline is cut short.
                ViewThatFits(in: .horizontal) {
                    content(toast).fixedSize()
                    content(toast).frame(maxWidth: 520)
                }
                .surface(radius: Radius.lg, fill: Theme.card, border: Theme.strokeStrong)
                .floating()
                .contentShape(.rect(cornerRadius: Radius.lg))
                .onTapGesture { if toast.failed { details = toast } }
                #if os(iOS)
                .gesture(DragGesture(minimumDistance: 12).onEnded {
                    if $0.translation.height > 20 { dismiss(toast) }
                })
                #endif
                .padding(.horizontal, Space.p16)
                .padding(.bottom, Space.p24)
                .transition(.move(edge: .bottom).combined(with: .opacity))
                .task(id: toast.id) {
                    guard !toast.failed else { return }
                    try? await Task.sleep(for: .seconds(5))
                    dismiss(toast)
                }
            }
        }
        .animation(Motion.emphasis, value: fleet.toast)
        .sheet(item: $details) { ToastDetails(toast: $0) }
    }

    private func content(_ toast: Toast) -> some View {
        HStack(spacing: Space.p12) {
            Image(systemName: toast.failed ? Tone.danger.symbol : Tone.success.symbol)
                .foregroundStyle(toast.failed ? Theme.failure : Theme.success)
            VStack(alignment: .leading, spacing: Space.p2) {
                Text(toast.text).font(Theme.label).foregroundStyle(Theme.text).lineLimit(1)
                // Wraps rather than cuts the reason (a sentence or two, up to four lines on an
                // iPhone); Details has the rest of the chain.
                if let cause = toast.cause {
                    Text(cause).font(Theme.meta).foregroundStyle(Theme.secondary).lineLimit(4)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            HStack(spacing: Space.p4) {
                if let key = toast.undo {
                    Button("Undo") { Task { await fleet.undoArchive(key) } }
                }
                #if os(macOS)
                if let file = toast.reveal {
                    Button("Show in Finder") { NSWorkspace.shared.activateFileViewerSelecting([file]) }
                }
                #endif
                if toast.failed {
                    Button("Details") { details = toast }
                }
            }
            .buttonStyle(.secondary)
            .controlSize(.small)
            if toast.failed {
                IconButton(symbol: "xmark", help: "Dismiss") { dismiss(toast) }
                    .controlSize(.small)
            }
        }
        .padding(.leading, Space.p16)
        .padding(.trailing, toast.failed ? Space.p8 : Space.p12)
        .padding(.vertical, Space.p8)
        .frame(minHeight: 48)
    }

    private func dismiss(_ toast: Toast) {
        if fleet.toast?.id == toast.id { fleet.toast = nil }
    }
}

extension Toast {
    /// Why a failure failed, its summary or else its first cause, on the toast's second line;
    /// Details has the rest.
    var cause: String? {
        guard failed else { return nil }
        if let summary { return summary }
        guard detail != nil else { return nil }
        return causes.first
    }

    /// The error's causes, outermost first, each as a sentence starts: "Cannot write the file".
    var causes: [String] {
        guard let detail else { return [] }
        return chainLines(detail).split(separator: "\n").map { $0.prefix(1).uppercased() + $0.dropFirst() }
    }
}

/// A failure toast's whole story: what failed as the title, then why, a cause a line,
/// selectable and wrapped, to read or copy.
struct ToastDetails: View {
    let toast: Toast
    @Environment(\.dismiss) private var dismiss

    private var message: String {
        ([toast.text] + toast.causes).joined(separator: "\n")
    }

    private var cause: some View {
        Text(toast.causes.isEmpty ? "No more detail." : toast.causes.joined(separator: "\n"))
            .font(Theme.body).foregroundStyle(Theme.secondary).textSelection(.enabled)
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(Space.p16)
    }

    var body: some View {
        VStack(spacing: 0) {
            HStack(alignment: .firstTextBaseline, spacing: Space.p8) {
                Image(systemName: Tone.danger.symbol).foregroundStyle(Theme.failure)
                Text(toast.text).font(Theme.heading).foregroundStyle(Theme.text)
                    .fixedSize(horizontal: false, vertical: true)
                Spacer(minLength: Space.p8)
                CopyButton(text: message)
                IconButton(symbol: "xmark", help: "Close") { dismiss() }
                    .keyboardShortcut(.cancelAction)
            }
            .padding(Space.p16)
            Rectangle().fill(Theme.stroke).frame(height: 1)
            // Scrolls only once the error outgrows the sheet.
            ViewThatFits(in: .vertical) {
                cause
                ScrollView { cause }
            }
            .frame(maxHeight: .infinity, alignment: .top)
        }
        .layer(.sheet)
        #if os(macOS)
        .frame(minWidth: 420, idealWidth: 560, minHeight: 200, idealHeight: 320)
        #else
        .presentationDetents([.medium, .large])
        #endif
    }
}
