import Herder
import SwiftUI

/// An approval or a question, answerable in place with large targets.
// screen: request-card
struct RequestCard: View {
    let request: PendingRequest
    let fleet: Fleet
    /// Shows which session asked, in a row that opens it; off inside that session's own view.
    var showsSession = true
    /// Opens the session from its row beside the list, on iPad and the Mac; `nil` pushes it.
    var open: ((SessionKey) -> Void)? = nil
    /// The session's composer below the card takes the user's own answer, so the card has no
    /// field of its own.
    var answersInComposer = false
    /// One plain line for an approval, saying which session wants to use what, over the
    /// command: where requests other sessions ask are listed.
    var compact = false
    @State private var answer = ""
    /// The choices ticked on a multi-select question, sent together with Submit.
    @State private var picks = Picks()
    /// The choice of a single-choice question given before Back brought it again.
    @State private var chosen: Int?
    /// The set a `store_secret` or `request_secret` goes to, when the user picked another than
    /// the agent's.
    @State private var storeSet: String?
    /// The value the owner typed for a `request_secret`, until it is stored.
    @State private var secretValue = SecretInput()
    /// Whether a choice was picked and its answer is on its way: out of reach, it waits for
    /// the connection, and a second tap would only send a second answer the machine refuses.
    @State private var answering = false
    /// Whether Allow or Deny was pressed and the answer is on its way: both wait for it.
    @State private var settling = false
    @Environment(\.touchLayout) private var touch

    var body: some View {
        VStack(alignment: .leading, spacing: Space.p12) {
            if compact, let ask = request.plainAsk {
                marked { compactApproval(ask) }
            } else if let secret = request.secretRequest {
                SecretRequestAsk(
                    request: request, fleet: fleet, secret: secret, picked: $storeSet, value: $secretValue,
                    context: AnyView(VStack(alignment: .leading, spacing: Space.p8) {
                        if showsSession { sessionLink }
                        reasonLines
                    }))
            } else if case .question(let text, let labels, let multiSelect) = request.kind {
                header
                if showsSession { sessionLink }
                questionAsk(QuestionText(text, choices: labels), multiSelect: multiSelect)
            } else {
                header
                if showsSession { sessionLink }
                // A long approval scrolls under the header rather than pushing it out of view.
                ViewThatFits(in: .vertical) {
                    approval
                    ScrollView { approval }.frame(maxHeight: 360)
                }
                // Outside the scroll, so short of room (the keyboard up under a pinned card) the
                // approval's text gives way and Allow and Deny stay.
                answerButtons(allow: request.secret == nil ? "Allow" : "Store") {
                    if let secret = request.secret {
                        await fleet.storeSecret(request, secret, in: storeSet ?? secret.set)
                    } else {
                        await fleet.answer(request, allow: true)
                    }
                }
            }
            if let refusal = fleet.refusals[request.session.key] {
                Text(refusal).font(Theme.meta).foregroundStyle(Theme.failure)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
        .padding(Space.p12)
        .surface()
        // The next question of a batch starts with nothing ticked, one Back brought again with
        // the answer it had.
        .onChange(of: request.requestId) {
            answering = false
            settling = false
            storeSet = nil
            secretValue = SecretInput()
            showGiven()
        }
        .onAppear(perform: showGiven)
    }

    /// The answer this question had on this device, before Back brought it again.
    private var given: Answer? {
        let key = request.session.key
        if let taken = fleet.takenBack[key], taken.questionId == request.requestId { return taken.answer }
        return fleet.heldAnswers(key).first { $0.questionId == request.requestId }?.answer
    }

    /// Whether an earlier question of the batch has its answer held, for Back to bring again.
    private var goesBack: Bool {
        request.isQuestion && fleet.heldAnswers(request.session.key).contains { $0.questionId != request.requestId }
    }

    private func showGiven() {
        answer = ""
        picks = Picks()
        chosen = nil
        switch given {
        case .choice(let index)?: chosen = Int(index)
        case .choices(let indices)?: picks = Picks(indices.map(Int.init))
        case .text(let text)? where !answersInComposer: answer = text
        default: break
        }
    }

    private func compactApproval(_ ask: (tool: String, detail: String?)) -> some View {
        VStack(alignment: .leading, spacing: Space.p8) {
            SessionButton(key: request.session.key, open: open) {
                Text(ask.detail == nil
                     ? "\(Text(request.session.title).fontWeight(.semibold)) asks"
                     : "\(Text(request.session.title).fontWeight(.semibold)) wants to use \(ask.tool)")
                    .font(Theme.body)
                    .foregroundStyle(Theme.text)
                    .multilineTextAlignment(.leading)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .contentShape(.rect)
            }
            .accessibilityHint("Opens the session")
            // What it would run, whole: what is approved is never behind a disclosure.
            command(ask.detail ?? ask.tool)
            answerButtons(allow: "Allow") { await fleet.answer(request, allow: true) }
        }
    }

    /// The card's needs-you glyph in its own column, as a callout's, with what it asks beside it.
    private func marked(@ViewBuilder _ content: () -> some View) -> some View {
        HStack(alignment: .top, spacing: Space.p12) {
            Image(systemName: request.isQuestion ? "questionmark.circle.fill" : "hand.raised.fill")
                .font(.body)
                .foregroundStyle(Theme.attention)
                .frame(height: 18)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: Space.p8) { content() }
                .frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    /// Deny, then the answer that lets the agent go on: regular push buttons at the card's
    /// trailing edge on the Mac, the default one last; two equal halves on a touch screen. Both
    /// wait while either answer is on its way, so a second tap sends nothing the machine refuses.
    private func answerButtons(allow: String, _ approve: @escaping () async -> Void) -> some View {
        HStack(spacing: Space.p8) {
            if !touch { Spacer(minLength: 0) }
            Button { settle { await fleet.answer(request, allow: false) } } label: {
                Text("Deny").frame(maxWidth: touch ? .infinity : nil)
            }
            .buttonStyle(.secondary)
            Button { settle(approve) } label: {
                Group {
                    if settling { ProgressView().controlSize(.small).tint(Theme.onAccent) } else { Text(allow) }
                }
                .frame(maxWidth: touch ? .infinity : nil)
            }
            .buttonStyle(.primary)
        }
        .controlSize(.regular)
        .fixedSize(horizontal: false, vertical: true)
        .layoutPriority(1)
        .padding(.top, Space.p4)
        .disabled(settling)
    }

    private func settle(_ answer: @escaping () async -> Void) {
        settling = true
        Task {
            await answer()
            settling = false
        }
    }

    /// The command or text an approval is about, as the agent gave it, wrapped only at its spaces:
    /// each word is laid out whole, with its space after it, so a path or branch never breaks
    /// after a slash or a hyphen unless it is wider than the card. A very long text, a script,
    /// wraps as text does. Its menu copies the command as given.
    private func command(_ text: String) -> some View {
        Group {
            if text.count <= 600 {
                let words = text.split(separator: " ", omittingEmptySubsequences: false)
                FlowLayout(spacing: 0, lineSpacing: Space.p2) {
                    ForEach(Array(words.enumerated()), id: \.offset) { index, word in
                        Text(index < words.count - 1 ? word + " " : word)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }
            } else {
                Text(text).fixedSize(horizontal: false, vertical: true)
            }
        }
        .font(Theme.mono)
        .foregroundStyle(Theme.text)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(text)
        .contextMenu { Button("Copy command") { Clipboard.string = text } }
        .padding(Space.p8)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Theme.raised, in: .rect(cornerRadius: Radius.md))
    }

    /// What the card asks of the user, as a question, after its needs-you glyph: "Allow Bash?",
    /// "Store a secret?", or "Question"; how many more wait after it, and how long it has waited.
    private var header: some View {
        HStack(alignment: .firstTextBaseline, spacing: Space.p8) {
            Image(systemName: request.isQuestion ? "questionmark.circle.fill" : "hand.raised.fill")
                .foregroundStyle(Theme.attention)
                .accessibilityHidden(true)
            Text(headline)
                .font(Theme.heading)
                .foregroundStyle(Theme.text)
                .lineLimit(1)
                .truncationMode(.tail)
                // Whole before the age: at the largest text sizes it was "Questi…" beside
                // "3 min. ago" on two lines.
                .layoutPriority(1)
            if let step = request.step {
                StepDots(number: step.number, of: step.of)
            } else if request.more > 0 {
                Badge("+\(request.more) more")
            }
            Spacer(minLength: Space.p8)
            if goesBack {
                Button { fleet.takeBack(request.session.key) } label: {
                    Label("Back", systemImage: "chevron.left")
                        .font(Theme.meta.weight(.medium))
                        .foregroundStyle(Theme.accent)
                        .hitOutset()
                }
                .buttonStyle(.plain)
                .fixedSize()
                .help("Back to the previous question")
                .accessibilityHint("Shows the previous question to change its answer")
                .accessibilityIdentifier("question-back")
            }
            // "now", "5 min. ago", "11 mo. ago": as the system says how long ago, never "340d".
            Text(request.since, format: .relative(presentation: .named, unitsStyle: .abbreviated))
                .font(Theme.meta).foregroundStyle(Theme.tertiary)
                .lineLimit(1)
        }
    }

    private var headline: String {
        if request.isQuestion { return "Question" }
        if request.secret != nil { return "Store a secret?" }
        guard let ask = request.plainAsk, ask.detail != nil else { return "Allow this?" }
        return "Allow \(ask.tool)?"
    }

    /// What an approval asks; its Allow and Deny are under it, outside its scroll.
    private var approval: some View {
        VStack(alignment: .leading, spacing: Space.p12) {
            switch request.kind {
            case .approval where request.secret != nil:
                if let secret = request.secret {
                    SecretStoreAsk(fleet: fleet, hostId: request.session.key.hostId, secret: secret, picked: $storeSet)
                }
                reasonLines
            case .approval(let summary):
                command(request.plainAsk?.detail ?? summary)
                reasonLines
            case .question:
                // A question is asked by `questionAsk`.
                EmptyView()
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    /// A question as the card asks it: short of room (the keyboard up under a pinned card, a
    /// long transcript, a long question) the text gives way, down to a few lines that scroll, and
    /// the choices, Submit and the answer field stay in full view. Only when the choices alone
    /// overflow do they scroll too, and Submit still stays.
    private func questionAsk(_ question: QuestionText, multiSelect: Bool) -> some View {
        VStack(alignment: .leading, spacing: Space.p12) {
            // Scrolled to its end, where the question itself usually is; the transcript above
            // has it whole too.
            FitsOrScrolls(least: Self.questionLeast, most: 220, anchor: .bottom) {
                MarkdownText(text: question.body)
            }
            reasonLines.fixedSize(horizontal: false, vertical: true)
            if answersInComposer, case .text(let text)? = given {
                Label("You answered: \(text)", systemImage: "arrow.uturn.backward")
                    .font(Theme.meta)
                    .foregroundStyle(Theme.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            if !question.choices.isEmpty {
                // Laid out before the text, so the choices take the room they need first.
                FitsOrScrolls(least: ChoiceButton.height * 2 + 6, most: .infinity) {
                    choiceList(question.choices, multiSelect: multiSelect)
                }
                .layoutPriority(1)
            }
            Group {
                if multiSelect, !question.choices.isEmpty {
                    HStack {
                        if !touch { Spacer(minLength: 0) }
                        Button {
                            guard let answer = picks.answer else { return }
                            settle { await fleet.answer(request, with: answer) }
                        } label: {
                            Group {
                                if settling { ProgressView().controlSize(.small).tint(Theme.onAccent) } else { Text("Submit") }
                            }
                            .frame(maxWidth: touch ? .infinity : nil)
                        }
                        .buttonStyle(.primary)
                        .disabled(picks.answer == nil || settling)
                        .accessibilityIdentifier("submit-choices")
                    }
                }
                if !answersInComposer {
                    answerField
                } else if !question.choices.isEmpty {
                    Label("Or type your own answer below", systemImage: "arrow.down")
                        .font(Theme.meta)
                        .foregroundStyle(Theme.tertiary)
                }
            }
            .fixedSize(horizontal: false, vertical: true)
            .layoutPriority(2)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    /// The least of the question's text the card shows: about three lines.
    private static let questionLeast: CGFloat = 66

    private func choiceList(_ choices: [QuestionText.Choice], multiSelect: Bool) -> some View {
        VStack(spacing: Space.p6) {
            ForEach(Array(choices.enumerated()), id: \.offset) { index, choice in
                if multiSelect {
                    ChoiceButton(index: index + 1, choice: choice, ticked: picks.ticked.contains(index)) {
                        picks.toggle(index)
                    }
                } else {
                    ChoiceButton(index: index + 1, choice: choice, chosen: chosen == index) {
                        guard !answering else { return }
                        answering = true
                        await fleet.answer(request, with: .choice(index: UInt32(index)))
                        answering = false
                    }
                    .disabled(answering)
                    .opacity(answering ? 0.5 : 1)
                }
            }
        }
    }

    /// The user's own answer, sent with Return or the arrow.
    private var answerField: some View {
        HStack(spacing: Space.p8) {
            TextField(labelsEmpty ? "Type an answer…" : "Or type your own answer…", text: $answer)
                .textFieldStyle(.plain)
                .font(Theme.body)
                .submitLabel(.send)
                .onSubmit(sendAnswer)
            Button(action: sendAnswer) {
                Image(systemName: "arrow.up")
                    .font(.caption.weight(.bold))
                    .foregroundStyle(typed.isEmpty ? Theme.tertiary : Theme.onAccent)
                    .frame(width: 24, height: 24)
                    .primaryFill(in: .circle, on: !typed.isEmpty)
                    .hitOutset()
            }
            .buttonStyle(.plain)
            .disabled(typed.isEmpty)
            .accessibilityLabel("Send answer")
        }
        .padding(.leading, Space.p12)
        .padding(.trailing, Space.p6)
        .frame(minHeight: ChoiceButton.height)
        .overlay(RoundedRectangle(cornerRadius: Radius.md).strokeBorder(Theme.strokeStrong))
    }

    private var typed: String { answer.trimmingCharacters(in: .whitespacesAndNewlines) }

    private var labelsEmpty: Bool {
        if case .question(_, let choices, _) = request.kind { return choices.isEmpty }
        return true
    }

    private func sendAnswer() {
        let text = typed
        guard !text.isEmpty else { return }
        Task { await fleet.answer(request, with: .text(text: text)) }
    }

    /// The session that asks, opening it as a session row does.
    private var sessionLink: some View {
        SessionButton(key: request.session.key, open: open) { sessionLine }
    }

    private var sessionLine: some View {
        // The title and machine wrap rather than cut; the machine's name stays whole.
        HStack(alignment: .firstTextBaseline, spacing: Space.p6) {
            StatusGlyph(state: request.session.state, size: 7)
            Text("\(Text(request.session.title).foregroundStyle(Theme.text)) \(Text("· \(request.session.machine.unbroken)").foregroundStyle(Theme.tertiary))")
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: .infinity, alignment: .leading)
            Image(systemName: "chevron.right").font(.caption2.weight(.bold)).foregroundStyle(Theme.tertiary)
        }
        .font(Theme.meta.weight(.medium))
        #if os(iOS)
        .frame(minHeight: 44)
        #else
        .frame(minHeight: 28)
        #endif
        .contentShape(.rect)
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier("request-session")
        .accessibilityHint("Opens the session")
    }

    @ViewBuilder private var reasonLines: some View {
        if let reason = request.reason {
            Label(reason, systemImage: "arrow.turn.up.right")
                .font(Theme.meta)
                .foregroundStyle(Theme.secondary)
        }
        if let note = request.note {
            Text("The primary says: \(note)").font(Theme.meta).italic().foregroundStyle(Theme.secondary)
        }
    }
}

/// `content` whole when it fits, else scrolling in at least `least` and at most `most` points.
private struct FitsOrScrolls<Content: View>: View {
    let least: CGFloat
    let most: CGFloat
    /// Where it starts scrolled to.
    var anchor: UnitPoint = .top
    @ViewBuilder let content: Content

    private var scroll: some View {
        ScrollView { content }
            .defaultScrollAnchor(anchor, for: .initialOffset)
            .scrollIndicatorsFlash(onAppear: true)
            .frame(minHeight: least, maxHeight: most)
    }

    var body: some View {
        ViewThatFits(in: .vertical) {
            content
            if anchor == .top {
                // The choices fade where they are cut off, as more to scroll to: cut mid-line,
                // "Firefox" read as broken.
                scroll.fadesLowerEdge()
            } else {
                scroll
            }
        }
    }
}

/// The choices ticked on a multi-select question.
struct Picks: Equatable {
    private(set) var ticked: Set<Int> = []

    init(_ ticked: [Int] = []) {
        self.ticked = Set(ticked)
    }

    /// Ticks choice `index`, or unticks it.
    mutating func toggle(_ index: Int) {
        ticked.formSymmetricDifference([index])
    }

    /// The answer of the ticked choices, in the question's order; `nil` while none is ticked.
    var answer: Answer? {
        ticked.isEmpty ? nil : .choices(indices: ticked.sorted().map(UInt32.init))
    }
}

/// "2 of 3" with a dot per question, the answered ones filled.
private struct StepDots: View {
    let number: Int
    let of: Int

    var body: some View {
        HStack(spacing: Space.p6) {
            HStack(spacing: 3) {
                ForEach(1...max(of, 1), id: \.self) { index in
                    Capsule()
                        .fill(index <= number ? Theme.attention : Theme.stroke)
                        .frame(width: index == number ? 12 : 5, height: 5)
                }
            }
            Text("\(number) of \(of)").font(Theme.caption.monospacedDigit()).foregroundStyle(Theme.secondary)
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("Question \(number) of \(of)")
    }
}

/// A question as the card shows it: its text, and its choices with what each means. The Claude
/// adapter writes each choice's description into the text as a `- **label**: description`
/// line; those lines move to their choice, and a label's "(Recommended)" becomes a badge.
struct QuestionText: Equatable {
    struct Choice: Equatable {
        let label: String
        var detail: String?
        var recommended = false
    }

    let body: String
    let choices: [Choice]

    init(_ text: String, choices labels: [String]) {
        var details: [String: String] = [:]
        var lines: [Substring] = []
        for line in text.split(separator: "\n", omittingEmptySubsequences: false) {
            if let match = line.wholeMatch(of: /- \*\*(.+?)\*\*: (.*)/), labels.contains(String(match.output.1)) {
                details[String(match.output.1)] = String(match.output.2)
            } else {
                lines.append(line)
            }
        }
        body = lines.joined(separator: "\n").trimmingCharacters(in: .whitespacesAndNewlines)
        choices = labels.map { label in
            let suffix = " (Recommended)"
            let recommended = label.hasSuffix(suffix)
            return Choice(label: recommended ? String(label.dropLast(suffix.count)) : label,
                          detail: details[label], recommended: recommended)
        }
    }
}

private struct ChoiceButton: View {
    #if os(iOS)
    static let height: CGFloat = 44
    #else
    static let height: CGFloat = 36
    #endif

    let index: Int
    let choice: QuestionText.Choice
    /// Whether a multi-select question's choice is ticked; `nil` for a single choice, which
    /// answers at once.
    var ticked: Bool? = nil
    /// Whether a single choice is the one given before Back brought its question again.
    var chosen = false
    let action: () async -> Void
    @State private var hovering = false

    var body: some View {
        Button {
            Task { await action() }
        } label: {
            HStack(alignment: .firstTextBaseline, spacing: Space.p12) {
                if let ticked {
                    Image(systemName: ticked ? "checkmark.square.fill" : "square")
                        .font(.body)
                        .foregroundStyle(ticked ? Theme.accent : Theme.tertiary)
                        .alignmentGuide(.firstTextBaseline) { $0[VerticalAlignment.center] + 4 }
                }
                Text("\(index)")
                    .font(Theme.caption.monospacedDigit())
                    .foregroundStyle(Theme.secondary)
                    .frame(width: 20, height: 20)
                    .background(Theme.raised, in: .rect(cornerRadius: Radius.xs))
                    .alignmentGuide(.firstTextBaseline) { $0[VerticalAlignment.center] + 4 }
                VStack(alignment: .leading, spacing: Space.p2) {
                    HStack(spacing: Space.p6) {
                        Text(choice.label).font(Theme.title).foregroundStyle(Theme.text)
                        if choice.recommended { Badge("Recommended") }
                    }
                    if let detail = choice.detail {
                        Text(MarkdownText.inline(detail)).font(Theme.meta).foregroundStyle(Theme.secondary)
                    }
                }
                .multilineTextAlignment(.leading)
                Spacer(minLength: 0)
            }
            .padding(.horizontal, Space.p12)
            .padding(.vertical, Space.p8)
            .frame(minHeight: Self.height)
            .selectionFill(in: RoundedRectangle(cornerRadius: Radius.md), selected: ticked == true || chosen,
                           off: AnyShapeStyle(hovering ? Theme.raised : Theme.card))
            .overlay(RoundedRectangle(cornerRadius: Radius.md)
                .strokeBorder(ticked == true || chosen ? .clear : Theme.strokeStrong))
            .contentShape(.rect)
            .animation(Motion.quick, value: hovering)
        }
        .buttonStyle(.plain)
        .onHover { hovering = $0 }
        .accessibilityAddTraits(ticked == true || chosen ? .isSelected : [])
    }
}

extension PendingRequest {
    /// A plain approval as its compact card says it: the tool, from the summary's `Tool: detail`,
    /// and the rest for Details. `nil` for a question, and for a secret, whose card asks more.
    var plainAsk: (tool: String, detail: String?)? {
        guard case .approval(let summary) = kind, secret == nil, secretRequest == nil else { return nil }
        guard let colon = summary.range(of: ": ") else { return (summary, nil) }
        let detail = summary[colon.upperBound...].trimmingCharacters(in: .whitespaces)
        return (String(summary[..<colon.lowerBound]), detail.isEmpty ? nil : detail)
    }
}

/// A request card's first line: its glyph in the attention colour, what it is ("Approval
/// needed", "Question") in plain text, where a batch is, then its age. `RequestCard` draws it,
/// and the design gallery with fixture data.
struct RequestCardHeader: View {
    let question: Bool
    var step: (number: Int, of: Int)?
    var more = 0
    let age: String

    var body: some View {
        HStack(spacing: 8) {
            Image(systemName: question ? "questionmark.bubble.fill" : "hand.raised.fill")
                .font(.subheadline.weight(.bold))
                .foregroundStyle(Theme.attention)
            Text(question ? "Question" : "Approval needed")
                .font(.subheadline.weight(.semibold))
                .foregroundStyle(Theme.text)
            if let step {
                StepDots(number: step.number, of: step.of)
            } else if more > 0 {
                Text("+\(more) more").font(.caption.weight(.semibold)).foregroundStyle(Theme.secondary)
            }
            Spacer()
            Text(age).font(.caption).foregroundStyle(Theme.tertiary)
        }
        .fixedSize(horizontal: false, vertical: true)
        .layoutPriority(1)
    }
}

/// A request card's answers (Deny, then Allow): full width on iOS, at the trailing edge on the
/// Mac. Laid out before the card's text, so short of room the text gives way and the answers
/// stay inside the card.
struct RequestAnswers<Content: View>: View {
    @ViewBuilder var content: Content

    var body: some View {
        HStack(spacing: 10) {
            #if os(macOS)
            Spacer(minLength: 0)
            #endif
            content
        }
        .fixedSize(horizontal: false, vertical: true)
        .layoutPriority(1)
    }
}

extension View {
    /// A request card's group: padded, on the card colour with a plain border; what it asks is
    /// in its glyph and title, never a coloured border.
    func requestCard() -> some View {
        padding(14)
            .background(.card, in: .rect(cornerRadius: Radius.lg))
            .overlay(RoundedRectangle(cornerRadius: Radius.lg).strokeBorder(Theme.stroke))
    }
}
