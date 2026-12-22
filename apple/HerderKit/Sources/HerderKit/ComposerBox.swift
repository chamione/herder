import Herder
import SwiftUI
import UniformTypeIdentifiers
#if os(macOS)
import AppKit
#else
import GameController
import PhotosUI
#endif

/// The prompt box: the text on top, and inside its bottom edge the settings menu (model,
/// account, machine, permissions) with the send (or stop) button; a footer bar under it says where
/// the session runs.
// screen: composer
struct ComposerBox<Footer: View>: View {
    @Binding var text: String
    /// Images going with the prompt: pasted, dropped or attached.
    @Binding var images: [Herder.Image]
    /// Files of any other type going with the prompt: dropped or attached. The agent gets them
    /// as paths on the session's machine, so they have no marker in the text.
    @Binding var files: [PromptFile]
    let placeholder: String
    /// Edges the box in a colour of its own, as in a child session.
    var tint: Color?
    /// The model menu's groups, from `ModelCatalog.groups`.
    let models: [ModelCatalog.Group]
    /// The provider and model in use; `""` is the provider's default.
    let current: ModelCatalog.Choice
    let mode: PermissionMode?
    let running: Bool
    let choose: (ModelCatalog.Choice) -> Void
    /// The settings the model menu offers after the models: account and machine.
    var settings: [SettingsSection] = []
    /// The skills the prompt can mention with `$`.
    var skills: [SessionSkill] = []
    let setMode: (PermissionMode) -> Void
    let send: () -> Void
    let stop: () -> Void
    /// The draft it writes, by `Draft.key`: Speak to Chat has it start dictating as it shows.
    var draftKey: String?
    @ViewBuilder var footer: Footer
    @State private var editing = false
    /// Long pastes, shown as chips and sent in place of their markers.
    @State private var pastes: [String] = []
    @State private var imageError: String?
    @State private var dictation = Dictation()
    @State private var dictatedDraft: (prefix: String, result: String)?
    /// Attachments still loading, as photos picked or images dropped: Send waits for them.
    @State private var loading = 0
    /// Send was pressed while words or attachments were on their way: it goes once they are in.
    @State private var sendsWhenReady = false
    /// That Send waits for dictated words too: if they fail, it does not go.
    @State private var sendWaitsForWords = false
    @AppStorage("dictationLanguage") private var dictationLanguage = ""
    @AppStorage("appleDictationLanguage") private var appleDictationLanguage = ""
    @AppStorage(Dictation.Engine.preferenceKey) private var dictationEngine: Dictation.Engine = Dictation.Engine.defaultEngine
    @AppStorage(ComposerWhisper.Model.preferenceKey) private var whisperModel: ComposerWhisper.Model = .turbo
    @AppStorage(Dictation.Engine.languagePreferenceKey) private var dictationLanguages = Dictation.Engine.defaultLanguages
    @State private var appleLanguages: Set<String> = []
    @Environment(\.scenePhase) private var scenePhase
    /// Who this composer is to `AppCommands`, which stops its dictation.
    @State private var composerId = UUID()
    #if os(iOS)
    /// Photos picked to attach, until they load.
    @State private var picked: [PhotosPickerItem] = []
    @State private var showsDictationSettings = false
    @State private var pickingPhotos = false
    @State private var takingPhoto = false
    @State private var importing = false
    @Environment(\.horizontalSizeClass) private var sizeClass
    #endif
    @Environment(\.passageComments) private var passageComments
    @Environment(\.focusesPrompt) private var focusesPrompt
    /// Where the caret is in `text`, as a UTF-16 offset, for the `$` mention typed there: the
    /// iPhone's editor says; `nil` is the end, as on the Mac.
    @State private var caret: Int?

    var body: some View {
        VStack(spacing: 0) {
            VStack(spacing: 0) {
                if !skillMatches.isEmpty {
                    SkillPicker(skills: Array(skillMatches.prefix(6)), choose: mention)
                    Rectangle().fill(Theme.stroke).frame(height: 1)
                } else if SkillMention.query(in: text, caret: caret) == "" && skills.isEmpty {
                    // A bare `$` with nothing to pick says why, rather than nothing at all.
                    Label("No skills yet. Add them under Skills.", systemImage: "book.closed")
                        .font(Theme.meta).foregroundStyle(Theme.tertiary)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(.horizontal, Space.p16).padding(.vertical, Space.p12)
                        .accessibilityIdentifier("skill-picker-empty")
                    Rectangle().fill(Theme.stroke).frame(height: 1)
                }
                if let passageComments, !passageComments.items.isEmpty { PassageCommentChips(comments: passageComments) }
                if !files.isEmpty { FileStrip(files: files) { files.remove(at: $0) } }
                #if os(macOS)
                PromptEditor(
                    text: $text, focused: $editing, images: images, pastes: pastes, skills: skills,
                    addImages: add, addFiles: attach, addPaste: addPaste, submit: submit,
                    complete: completeMention)
                    .overlay(alignment: .topLeading) {
                        if text.isEmpty { Text(placeholder).foregroundStyle(Theme.tertiary).allowsHitTesting(false) }
                    }
                    .padding(.horizontal, Space.p16)
                    .padding(.top, Space.p12)
                    .padding(.bottom, Space.p4)
                #else
                if !images.isEmpty { AttachmentStrip(images: images, remove: remove) }
                let mentioned = SkillMention.mentioned(in: text, skills: skills)
                if !mentioned.isEmpty {
                    SkillStrip(skills: mentioned) { text = SkillMention.remove($0.name, from: text) }
                }
                PromptEditor(
                    text: $text, focused: $editing, caret: $caret, addImages: add, addPaste: addPaste, submit: submit,
                    complete: completeMention)
                    .overlay(alignment: .topLeading) {
                        if text.isEmpty { Text(placeholder).foregroundStyle(Theme.tertiary).allowsHitTesting(false) }
                    }
                    .padding(.horizontal, compact ? Space.p12 : Space.p16)
                    .padding(.top, Space.p12)
                    .padding(.bottom, Space.p4)
                    .frame(maxWidth: .infinity, alignment: .topLeading)
                #endif
                if !dictation.partial.isEmpty {
                    Text(dictation.partial)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .foregroundStyle(Theme.secondary)
                        .lineLimit(4).truncationMode(.head)
                        .padding(.horizontal, compact ? Space.p12 : Space.p16)
                        .padding(.bottom, Space.p4)
                        .accessibilityLabel("Live dictation: \(dictation.partial)")
                }
                // On a line of its own, so it reads whole on a phone.
                if let problem = imageError ?? dictation.error {
                    Label(problem, systemImage: "exclamationmark.triangle.fill")
                        .font(Theme.meta).foregroundStyle(Theme.failure)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(.horizontal, compact ? Space.p12 : Space.p16)
                        .padding(.bottom, Space.p4)
                        .accessibilityIdentifier("composer-problem")
                }
                toolbar
                .padding(.horizontal, Space.p8)
                .padding(.bottom, Space.p8)
            }
            .surface(radius: Radius.xl, border: edge)
            .contentShape(.rect)
            .onTapGesture { focus() }
            .onDrop(of: [.fileURL, .image], isTargeted: nil) { providers in
                loading += 1
                Task {
                    // A file on this device goes by its URL, as picked; an image dragged out of
                    // an app, by its bytes.
                    let urls = await FileAttachment.urls(providers)
                    if urls.isEmpty {
                        text += add(await ImageAttachment.load(providers))
                    } else {
                        attach(urls)
                    }
                    loading -= 1
                }
                return true
            }
            // Where it runs, as plain text under the box, lined up with the prompt's text.
            HStack(spacing: compact ? Space.p12 : Space.p16) {
                HStack(spacing: compact ? Space.p12 : Space.p16) { footer }
                    .frame(minWidth: 0, maxWidth: .infinity, alignment: .leading)
                if !dictation.waveform.isEmpty { dictationWaveform }
                dictationLanguageMenu.composerControl("dictation-language")
            }
                .font(Theme.meta)
                .foregroundStyle(Theme.tertiary)
                // One line on a phone too: what does not fit truncates rather than wrapping.
                .lineLimit(compact ? 1 : nil)
                .padding(.horizontal, compact ? Space.p12 : Space.p16)
                .padding(.vertical, Space.p8)
                .frame(maxWidth: .infinity, alignment: .leading)
        }
        #if os(iOS)
        .sheet(isPresented: $showsDictationSettings) {
            NavigationStack {
                DictationSettings()
                    .navigationTitle("Dictation")
                    .toolbar { Button("Done") { showsDictationSettings = false } }
            }
        }
        .photosPicker(isPresented: $pickingPhotos, selection: $picked, matching: .images,
                      preferredItemEncoding: .compatible)
        .onChange(of: picked) {
            guard !picked.isEmpty else { return }
            let items = picked
            picked = []
            loading += 1
            Task {
                await attach(items)
                loading -= 1
            }
        }
        .fullScreenCover(isPresented: $takingPhoto) {
            CameraPicker { data in
                takingPhoto = false
                if let data { attach(photo: data) }
            }
            .ignoresSafeArea()
        }
        .fileImporter(isPresented: $importing, allowedContentTypes: [.item], allowsMultipleSelection: true) { result in
            switch result {
            case .success(let urls): attach(urls)
            case .failure(let error): imageError = error.localizedDescription
            }
        }
        #endif
        .task(id: dictationEngine) {
            if dictationEngine == .apple { appleLanguages = await ComposerApple.supportedLanguages() }
        }
        .onChange(of: dictationEngine) {
            dictatedDraft = nil
            dictation.forgetRecording()
        }
        .onAppear { if focusesOnAppear { focus() } }
        // Dictate in the menu bar.
        .focusedSceneValue(\.dictationCommand, DictationCommand(listening: dictation.listening, toggle: toggleDictation))
        // Speak to Chat: it listens once this draft shows, after the draft's kept text is in.
        .onChange(observing: { AppCommands.shared.listening }, initial: true) { _, _ in
            guard AppCommands.shared.takeListening(for: draftKey) else { return }
            if !dictation.listening, !dictation.transcribing { toggleDictation() }
        }
        // So Speak to Chat's key stops what it started.
        .onChange(of: dictation.listening) { _, listening in
            AppCommands.shared.dictation(composerId, stop: listening ? { [dictation] in dictation.stop() } : nil)
        }
        // So Speak to Chat dictates here while this shows, rather than opening a chat.
        .onAppear { AppCommands.shared.composer(composerId, toggle: toggleDictation) }
        .onChange(of: draftKey) {
            sendsWhenReady = false
            dictation.cancel()
        }
        // A Send that waited goes once the dictation and the attachments are in.
        .onChange(of: arriving) { _, arriving in
            if !arriving { sendWhenReady() }
        }
        .onChange(of: scenePhase) { _, phase in
            // Leaving the app ends the recording but keeps and transcribes what was said.
            if phase == .background { dictation.stop() }
        }
        .onDisappear {
            dictation.cancel()
            AppCommands.shared.dictation(composerId, stop: nil)
            AppCommands.shared.composer(composerId, toggle: nil)
        }
        .onChange(of: text) {
            if let dictatedDraft, text != dictatedDraft.result {
                self.dictatedDraft = nil
                dictation.forgetRecording()
            }
            // A chip deleted from the text takes its image or paste with it.
            PromptText.prune(.image, items: &images, text: &text)
            PromptText.prune(.paste, items: &pastes, text: &text)
        }
    }

    /// Attach, the model menu (with permissions), dictation and send, inside the box's bottom edge.
    /// Attach leads the row and the mic sits by Send, on its far side, so a thumb reaching for
    /// one does not land on the other.
    private var toolbar: some View {
        HStack(spacing: 4) {
            attachControl.composerControl("attach")
            // Permissions are set once and left, so they wait in this menu rather than taking the
            // row's width from the model's name, which yields last.
            ModelPicker(groups: models, current: current, sections: settings + [permissionsSection], choose: choose)
                .layoutPriority(1)
                .composerControl("model")
            Spacer(minLength: Space.p8)
            if dictation.preparingModel || dictation.transcribing {
                Label {
                    Text(dictation.preparingModel ? "Preparing speech model…" : "Transcribing…")
                } icon: { ProgressView().controlSize(.mini) }
                    .font(Theme.meta).foregroundStyle(Theme.tertiary).lineLimit(1)
            }
            DictationButton(listening: dictation.listening, action: toggleDictation)
                .disabled(dictation.transcribing || sendsWhenReady)
                .composerControl("dictate")
            if running && nothingToSend && !arriving {
                CircleButton(symbol: "stop.fill", help: "Interrupt", action: stop).composerControl("stop")
            } else {
                // While dictating, Send stops the recording and sends once its words are in.
                CircleButton(symbol: "arrow.up", help: "Send", shortcut: .send, busy: sendsWhenReady, action: submit)
                    .disabled((nothingToSend && !arriving) || sendsWhenReady)
                    .keyboardShortcut(.send)
                    .composerControl("send")
            }
        }
    }

    /// The modes in the order the permissions section lists them. Computed: a generic type
    /// cannot hold a static stored property.
    private static var permissionModes: [PermissionMode] { [.readOnly, .ask, .autoEdit, .fullAccess] }

    /// What the agent may do without asking, as the model menu's last section.
    private var permissionsSection: SettingsSection {
        SettingsSection(
            kind: .permissions,
            options: Self.permissionModes.map { SettingsOption(id: $0.label, title: $0.label, current: $0 == mode) }
        ) { id in
            if let picked = Self.permissionModes.first(where: { $0.label == id }) { setMode(picked) }
        }
    }

    private var dictationWaveform: some View {
        let levels = dictation.waveform
        return HStack(spacing: 2) {
            ForEach(levels.indices, id: \.self) { index in
                Capsule()
                    .frame(width: 2, height: 2 + 14 * CGFloat(levels[index]))
            }
        }
        .foregroundStyle(Theme.secondary)
        .frame(height: 16)
        .accessibilityLabel("Microphone signal")
    }

    private var preferredDictationLanguages: Set<String> {
        Set(dictationLanguages.split(separator: ",").map(String.init)).intersection(Dictation.languages)
    }

    private var allowedDictationLanguages: Set<String> {
        let supported = dictationEngine == .apple ? appleLanguages : Set(Dictation.languages)
        return preferredDictationLanguages.isEmpty ? supported : supported.intersection(preferredDictationLanguages)
    }

    private var activeDictationLanguage: String? {
        let code = dictationEngine == .apple ? appleDictationLanguage : dictationLanguage
        return allowedDictationLanguages.contains(code) ? code : nil
    }

    private var dictationLanguageMenu: some View {
        let selection = dictationEngine == .apple ? $appleDictationLanguage : $dictationLanguage
        let defaultName = dictationEngine == .apple ? "Preferred language" : "Auto-detect"
        return Menu {
            Picker("Dictation language", selection: Binding(
                get: { activeDictationLanguage ?? "" }, set: { selection.wrappedValue = $0 }
            )) {
                Text(defaultName).tag("")
                ForEach(Dictation.languageNames.filter { allowedDictationLanguages.contains($0.code) }, id: \.code) { language in
                    Text(language.name).tag(language.code)
                }
            }
            if dictation.canRetry, let dictatedDraft, dictatedDraft.result == text, activeDictationLanguage != nil {
                Button("Retry last dictation", action: retryDictation)
            }
            #if os(iOS)
            Button("Dictation settings…") { showsDictationSettings = true }
            #else
            SettingsLink { Text("Dictation settings…") }
            #endif
        } label: {
            SwiftUI.Image(systemName: "globe")
                .font(.caption)
                .foregroundStyle(Theme.secondary)
                .frame(minWidth: ControlHeight.md, minHeight: ControlHeight.md)
                .hitTarget()
        }
        .menuStyle(.button).buttonStyle(.plain).menuIndicator(.hidden)
        .disabled(dictation.listening || dictation.transcribing)
        .accessibilityLabel("Dictation language")
        .accessibilityValue(Dictation.languageNames.first { $0.code == activeDictationLanguage }?.name ?? defaultName)
        .help("Dictation language")
    }

    /// Attach: on the Mac it picks files; on iOS it offers the camera, the photo library and
    /// files.
    @ViewBuilder private var attachControl: some View {
        #if os(macOS)
        Button(action: attach) { attachLabel }
            .buttonStyle(IconButtonStyle())
            .help("Attach files and images (or paste or drop them)")
            .accessibilityLabel("Attach")
            .accessibilityIdentifier("attach")
        #else
        Menu {
            if CameraPicker.available {
                Button { takingPhoto = true } label: { Label("Take photo", systemImage: "camera") }
                    .accessibilityIdentifier("attach-camera")
            }
            // A `PhotosPicker` in a menu goes with the menu as it closes, before it presents.
            Button { pickingPhotos = true } label: { Label("Photo library", systemImage: "photo.on.rectangle") }
                .accessibilityIdentifier("attach-images")
            Button { importing = true } label: { Label("Choose files", systemImage: "folder") }
                .accessibilityIdentifier("attach-files")
        } label: {
            attachLabel
        }
        .menuStyle(.button).buttonStyle(IconButtonStyle()).menuIndicator(.hidden)
        .accessibilityLabel("Attach")
        .accessibilityIdentifier("attach")
        #endif
    }

    private var isFocused: Bool { editing }

    private var attachLabel: some View {
        SwiftUI.Image(systemName: "plus")
    }

    /// The box's border: the child session's colour when it has one, stronger while typing.
    private var edge: Color {
        if let tint { return tint.opacity(isFocused ? 0.7 : 0.4) }
        return isFocused ? Theme.strokeStrong : Theme.stroke
    }

    /// A phone's width: the box and its footer sit closer to the edges.
    private var compact: Bool {
        #if os(macOS)
        false
        #else
        sizeClass == .compact
        #endif
    }

    /// The prompt takes focus as it appears on the Mac and on an iPad with a hardware keyboard,
    /// unless the session opened in place of one archived from its list, whose keyboard it keeps.
    /// On iPhone the session opens on its transcript: the keyboard waits for a tap on the prompt.
    private var focusesOnAppear: Bool {
        guard focusesPrompt else { return false }
        #if os(macOS)
        return true
        #else
        return UIDevice.current.userInterfaceIdiom == .pad && GCKeyboard.coalesced != nil
        #endif
    }

    private func focus() { editing = true }

    private var trimmed: String { text.trimmingCharacters(in: .whitespacesAndNewlines) }

    private var nothingToSend: Bool { trimmed.isEmpty && images.isEmpty && files.isEmpty && (passageComments?.items.isEmpty ?? true) }

    /// Words being dictated or transcribed, or attachments loading, that the prompt is to carry.
    private var arriving: Bool { dictation.listening || dictation.transcribing || loading > 0 }

    /// The skills the `$` mention being typed picks.
    private var skillMatches: [SessionSkill] {
        SkillMention.query(in: text, caret: caret).map { SkillMention.matches($0, in: skills) } ?? []
    }

    private func mention(_ skill: SessionSkill) {
        let completed = SkillMention.complete(text, with: skill.name, caret: caret)
        if caret != nil { caret = completed.caret }
        text = completed.text
        focus()
    }

    /// Chooses the skill picker's first skill, as Tab does; `false` when the picker is closed.
    private func completeMention() -> Bool {
        guard let first = skillMatches.first else { return false }
        mention(first)
        return true
    }

    /// Return or Send: picks a skill, or sends the draft. While dictating it stops recording, and
    /// the draft goes once the words are transcribed into it and any attachment has loaded.
    private func submit() {
        let dictating = dictation.interceptSubmit()
        if dictating || loading > 0 {
            // Only what fails from now on holds the send back.
            imageError = nil
            sendWaitsForWords = dictating
            sendsWhenReady = true
            return
        }
        if completeMention() { return }
        sendNow()
    }

    /// Sends a draft whose Send waited, unless the dictation or an attachment failed: then
    /// the draft stays, with the error.
    private func sendWhenReady() {
        guard sendsWhenReady else { return }
        sendsWhenReady = false
        guard !sendWaitsForWords || dictation.error == nil, imageError == nil, !nothingToSend else { return }
        sendNow()
    }

    private func sendNow() {
        dictation.cancel()
        dictatedDraft = nil
        text = PromptText.commenting(PromptText.expand(text, pastes: pastes), comments: passageComments?.items ?? [])
        passageComments?.items = []
        pastes = []
        send()
    }

    private func toggleDictation() {
        if dictation.listening {
            dictation.stop()
            return
        }
        guard !dictation.transcribing, !sendsWhenReady else { return }
        let engine = dictationEngine
        let language = activeDictationLanguage
        focus()
        dictatedDraft = nil
        dictation.start(language: language, engine: engine, preferred: preferredDictationLanguages, whisperModel: whisperModel) { heard in
            let prefix = text
            text = Dictation.appending(heard, to: prefix)
            if engine == dictationEngine { dictatedDraft = (prefix, text) }
        }
    }

    private func retryDictation() {
        guard let previous = dictatedDraft, previous.result == text,
              let language = activeDictationLanguage else { return }
        dictation.retry(language: language) { heard in
            guard text == previous.result else { return }
            text = Dictation.appending(heard, to: previous.prefix)
            dictatedDraft = (previous.prefix, text)
        }
    }

    private func remove(_ index: Int) {
        PromptText.remove(.image, at: index, items: &images, text: &text)
    }

    /// The bytes of the images and files the prompt carries.
    private var carried: Int {
        images.reduce(0) { $0 + $1.data.count } + files.reduce(0) { $0 + $1.data.count }
    }

    /// Adds the images that fit in the prompt, and says so when one does not; returns a
    /// `[Image #N]` marker for each, numbered in the order they go to the agent, so the prompt
    /// can refer to them.
    private func add(_ added: [Herder.Image]) -> String {
        let fitting = ImageAttachment.fitting(added, carried: carried)
        if let refused = fitting.refused { imageError = refused }
        return fitting.images.map { image in
            images.append(image)
            return PromptText.marker(.image, images.count)
        }
        .map { marker in text.isEmpty || text.hasSuffix(" ") || text.hasSuffix("\n") ? marker + " " : " " + marker + " " }
        .joined()
    }

    /// Attaches files picked, imported or dropped: pictures as images, with their markers at
    /// the end of the text, anything else as files. Says why one could not go.
    private func attach(_ urls: [URL]) {
        // Files imported on iOS are outside the app's sandbox until it asks.
        let scoped = urls.filter { $0.startAccessingSecurityScopedResource() }
        defer { scoped.forEach { $0.stopAccessingSecurityScopedResource() } }
        let sorted = FileAttachment.sort(urls)
        imageError = sorted.refused
        text += add(sorted.images)
        let fitting = FileAttachment.fitting(sorted.files, carried: carried)
        files += fitting.files
        if let refused = fitting.refused { imageError = refused }
    }

    /// Keeps a long paste; returns its `[Pasted text #N]` marker.
    private func addPaste(_ pasted: String) -> String {
        pastes.append(pasted)
        return PromptText.marker(.paste, pastes.count) + " "
    }

    #if os(macOS)
    /// Picks files of any type to attach, several at once.
    private func attach() {
        let panel = NSOpenPanel()
        panel.allowsMultipleSelection = true
        panel.canChooseDirectories = false
        guard panel.runModal() == .OK else { return }
        attach(panel.urls)
    }
    #else
    /// Attaches photos picked from the library, in the order they were picked.
    private func attach(_ items: [PhotosPickerItem]) async {
        var added: [Herder.Image] = []
        imageError = nil
        for item in items {
            do {
                guard let data = try await item.loadTransferable(type: Data.self) else { continue }
                added.append(try ImageAttachment.make(data))
            } catch {
                imageError = error.localizedDescription
            }
        }
        text += add(added)
    }

    /// Attaches a photo the camera took, its marker at the end of the text.
    private func attach(photo data: Data) {
        do {
            imageError = nil
            text += add([try ImageAttachment.make(data)])
        } catch {
            imageError = error.localizedDescription
        }
    }
    #endif
}

extension View {
    /// The look of a menu's label in the composer's bottom row (`ModelPicker`):
    /// quiet text that lights while hovered or open.
    func composerMenuLabel(active: Bool) -> some View {
        font(Theme.label)
            .foregroundStyle(active ? Theme.text : Theme.secondary)
            .padding(.horizontal, Space.p8)
            .frame(height: ControlHeight.md)
            .background(active ? Theme.hover : .clear, in: .rect(cornerRadius: Radius.sm))
            .contentShape(.rect)
            .animation(Motion.quick, value: active)
            .hitTarget()
    }
}

/// The composer's microphone: dictates on this device, pulsing while it listens.
// screen: dictation
struct DictationButton: View {
    let listening: Bool
    let action: () -> Void
    @State private var hovering = false

    var body: some View {
        Button(action: action) {
            // `IconButton`'s look; listening holds its hover fill and pulses.
            SwiftUI.Image(systemName: listening ? "mic.fill" : "mic")
                .font(.callout.weight(.medium))
                .foregroundStyle(listening || hovering ? Theme.text : Theme.secondary)
                .symbolEffect(.pulse, isActive: listening)
                .frame(width: ControlHeight.md, height: ControlHeight.md)
                .background(listening ? Theme.raised : hovering ? Theme.hover : .clear,
                            in: .rect(cornerRadius: Radius.sm))
                .animation(Motion.quick, value: hovering)
                .hitTarget()
        }
        .buttonStyle(.plain)
        .onHover { hovering = $0 }
        // Its key is the menu bar's Dictate (`HerderCommands`).
        .help(listening ? "Stop dictating" : "Dictate, on this device", shortcut: .dictate)
        .accessibilityLabel(listening ? "Stop dictating" : "Dictate")
    }
}

/// A footer item: an icon and text, as a menu when it can change.
struct FooterItem<Items: View>: View {
    let symbol: String
    let text: String
    @ViewBuilder var items: Items

    var body: some View {
        Menu {
            items
        } label: {
            HStack(spacing: Space.p4) {
                Image(systemName: symbol)
                Text(text).lineLimit(1)
                Image(systemName: "chevron.down").font(.caption2)
            }
            .contentShape(.rect)
            .hitTarget()
        }
        .menuStyle(.button).buttonStyle(.plain).menuIndicator(.hidden)
        // Truncates rather than widening the footer past a phone's width.
        .fixedSize(horizontal: false, vertical: true)
    }
}

/// A round send/stop button in the primary style; a quiet grey while it is disabled.
struct CircleButton: View {
    let symbol: String
    let help: String
    /// The shortcut its tooltip names.
    var shortcut: Shortcut?
    /// Spins in place of its symbol, as Send does while it waits for a dictation's words.
    var busy = false
    let action: () -> Void
    @Environment(\.isEnabled) private var enabled

    var body: some View {
        Button(action: action) {
            Group {
                if busy {
                    ProgressView().controlSize(.mini)
                } else {
                    Image(systemName: symbol)
                        .font(.callout.weight(.bold))
                        .foregroundStyle(enabled ? Theme.onAccent : Theme.tertiary)
                }
            }
            .frame(width: ControlHeight.md, height: ControlHeight.md)
            .primaryFill(in: .circle, on: enabled)
            .animation(Motion.quick, value: enabled)
            .hitTarget()
        }
        .buttonStyle(.plain)
        .tooltip(shortcut.map { Keymap.shared.help(help, $0) } ?? help)
        .accessibilityLabel(help)
    }
}

extension Fleet {
    /// The providers a machine has accounts for, in a steady order, so a view can follow them.
    func providers(on hostId: HostId) -> [Provider] {
        Set(machines.first { $0.hostId == hostId }?.accounts.map(\.provider) ?? []).sorted()
    }

    /// Why a new session cannot start on machine `name`: it has no account of `provider`, or
    /// none at all while no provider is picked.
    static func noAccount(on name: String, provider: Provider) -> String {
        provider.isEmpty ? "\(name) has no accounts yet."
            : "\(name) has no \(ModelCatalog.providerName(provider)) account."
    }

    /// The model menu's groups on a machine: the models it offers for the providers, with the
    /// ones used there.
    func modelGroups(
        on hostId: HostId, providers: [Provider], current: ModelCatalog.Choice, offersDefault: Bool
    ) -> [ModelCatalog.Group] {
        let statuses = machines.first { $0.hostId == hostId }?.providers ?? []
        return ModelCatalog.groups(
            providers: providers, current: current,
            used: Dictionary(uniqueKeysWithValues: Set(providers).map { ($0, lists.usedModels[hostId]?[$0] ?? []) }),
            offersDefault: offersDefault,
            served: Dictionary(statuses.map { ($0.provider, $0.models) }, uniquingKeysWith: { first, _ in first }))
    }

    /// What a new session on a machine starts on: the default provider there, on its default
    /// model.
    func draftChoice(on hostId: HostId, projectId: String?) -> ModelCatalog.Choice {
        let provider = defaultProvider(on: hostId, projectId: projectId) ?? ""
        return ModelCatalog.Choice(provider: provider, model: ModelCatalog.defaultModel(provider))
    }

    /// A draft's choice once it moves to another machine: kept while that machine has an
    /// account for its provider, else that machine's default.
    func draftChoice(_ choice: ModelCatalog.Choice, movedTo hostId: HostId, projectId: String?) -> ModelCatalog.Choice {
        providers(on: hostId).contains(choice.provider) ? choice : draftChoice(on: hostId, projectId: projectId)
    }
}

/// Where the composer's bottom-row controls lay out, by name, in global coordinates: what
/// `ComposerLayoutTests` checks the row's order against.
struct ComposerControlFrames: PreferenceKey {
    static let defaultValue: [String: CGRect] = [:]

    static func reduce(value: inout [String: CGRect], nextValue: () -> [String: CGRect]) {
        value.merge(nextValue()) { $1 }
    }
}

extension View {
    fileprivate func composerControl(_ name: String) -> some View {
        background(GeometryReader { proxy in
            Color.clear.preference(key: ComposerControlFrames.self, value: [name: proxy.frame(in: .global)])
        })
    }
}

extension EnvironmentValues {
    /// Whether a session's prompt takes the keyboard as it appears (`ComposerBox`).
    @Entry var focusesPrompt = true
}
