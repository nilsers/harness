import PhotosUI
import SwiftUI

struct ChatView: View {
    @Environment(\.colorScheme) private var colorScheme
    @State var viewModel: ChatViewModel
    @State private var selectedPhoto: PhotosPickerItem?
    @State private var isShowingInspector = false
    @FocusState private var isComposerFocused: Bool

    private var palette: TuiPalette {
        TuiPalette.forScheme(colorScheme)
    }

    var body: some View {
        VStack(spacing: 0) {
            if !viewModel.pendingApprovals.isEmpty {
                approvalBanner
            }

            ScrollViewReader { proxy in
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: 10) {
                        ForEach(Array(viewModel.transcript.enumerated()), id: \.offset) { idx, item in
                            TranscriptItemView(item: item, client: viewModel.client, palette: palette)
                                .id(idx)
                        }

                        if !viewModel.streamingReasoning.isEmpty {
                            TuiReasoningRow(
                                text: viewModel.streamingReasoning,
                                isLive: true,
                                palette: palette
                            )
                        }

                        if !viewModel.streamingContent.isEmpty {
                            TuiMarkdownView(text: viewModel.streamingContent, palette: palette)
                                .padding(.horizontal, 12)
                                .padding(.vertical, 4)
                        }

                        if let liveTool = viewModel.liveTool {
                            LiveToolCard(tool: liveTool, palette: palette)
                        }

                        if viewModel.status == .thinking {
                            HStack(spacing: 8) {
                                ProgressView()
                                    .controlSize(.small)
                                Text("Thinking on laptop…")
                                    .font(.system(.caption, design: .monospaced))
                                    .foregroundStyle(palette.mutedFg)
                            }
                            .padding(.horizontal, 12)
                            .padding(.vertical, 4)
                        }

                        Color.clear
                            .frame(height: 1)
                            .id("BOTTOM_ANCHOR")
                    }
                    .padding(.vertical, 10)
                }
                .background(palette.canvasBg)
                .scrollDismissesKeyboard(.interactively)
                .onTapGesture {
                    isComposerFocused = false
                }
                .onChange(of: viewModel.transcript.count) {
                    withAnimation { proxy.scrollTo("BOTTOM_ANCHOR", anchor: .bottom) }
                }
                .onChange(of: viewModel.streamingContent.count) {
                    proxy.scrollTo("BOTTOM_ANCHOR", anchor: .bottom)
                }
            }

            if let err = viewModel.errorMessage {
                Text(err)
                    .font(.system(.caption, design: .monospaced))
                    .foregroundStyle(palette.red)
                    .padding(.horizontal, 12)
                    .padding(.vertical, 4)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(palette.toolErrBg)
            }

            composerBar
        }
        .background(palette.canvasBg)
        .navigationTitle(viewModel.title)
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .topBarTrailing) {
                HStack(spacing: 12) {
                    Circle()
                        .fill(viewModel.isConnected ? palette.green : palette.yellow)
                        .frame(width: 8, height: 8)
                    Button {
                        isShowingInspector = true
                    } label: {
                        Image(systemName: "slider.horizontal.3")
                    }
                }
            }
            ToolbarItemGroup(placement: .keyboard) {
                Spacer()
                Button {
                    isComposerFocused = false
                } label: {
                    Image(systemName: "keyboard.chevron.compact.down")
                }
            }
        }
        .sheet(item: Binding(
            get: { viewModel.pendingApprovals.first },
            set: { _ in }
        )) { approval in
            ApprovalSheet(approval: approval) { decision in
                Task { await viewModel.replyApproval(approval, decision: decision) }
            }
        }
        .sheet(item: Binding(
            get: { viewModel.pendingElicitations.first },
            set: { _ in }
        )) { elicit in
            ElicitationSheet(elicitation: elicit) { action, text in
                Task { await viewModel.replyElicitation(elicit, action: action, text: text) }
            }
        }
        .sheet(isPresented: $isShowingInspector) {
            SessionInspectorSheet(viewModel: viewModel)
        }
        .onChange(of: selectedPhoto) { _, newItem in
            guard let newItem else { return }
            Task {
                if let data = try? await newItem.loadTransferable(type: Data.self) {
                    await viewModel.uploadPhotoData(data)
                }
                selectedPhoto = nil
            }
        }
        .task {
            await viewModel.start()
        }
        .onDisappear {
            viewModel.stop()
        }
    }

    private var approvalBanner: some View {
        HStack {
            Image(systemName: "exclamationmark.shield.fill")
                .foregroundStyle(palette.yellow)
            Text("Action awaiting approval (\(viewModel.pendingApprovals.count))")
                .font(.system(.caption, design: .monospaced).bold())
            Spacer()
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .background(palette.yellow.opacity(0.18))
    }

    private var composerBar: some View {
        VStack(spacing: 6) {
            if !viewModel.pendingImages.isEmpty {
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack {
                        ForEach(viewModel.pendingImages) { img in
                            HStack(spacing: 4) {
                                Image(systemName: "photo")
                                Text(img.label)
                                    .lineLimit(1)
                                Button {
                                    viewModel.pendingImages.removeAll { $0.id == img.id }
                                } label: {
                                    Image(systemName: "xmark.circle.fill")
                                }
                            }
                            .font(.system(.caption2, design: .monospaced))
                            .padding(.horizontal, 8)
                            .padding(.vertical, 4)
                            .background(palette.inlineCodeBg)
                            .foregroundStyle(palette.cyan)
                            .clipShape(Capsule())
                        }
                    }
                    .padding(.horizontal, 12)
                }
            }

            HStack(spacing: 8) {
                Menu {
                    ForEach(ExecutionMode.allCases) { m in
                        Button {
                            Task { await viewModel.updateMode(m) }
                        } label: {
                            if m == viewModel.mode {
                                Label(m.displayName, systemImage: "checkmark")
                            } else {
                                Text(m.displayName)
                            }
                        }
                    }
                } label: {
                    Text(viewModel.mode.displayName.uppercased())
                        .font(.system(.caption2, design: .monospaced).bold())
                        .padding(.horizontal, 8)
                        .padding(.vertical, 3)
                        .background(palette.inlineCodeBg)
                        .foregroundStyle(palette.cyan)
                        .clipShape(RoundedRectangle(cornerRadius: 4))
                }

                Toggle(isOn: $viewModel.isGoalMode) {
                    Text("GOAL")
                        .font(.system(.caption2, design: .monospaced).bold())
                }
                .toggleStyle(.button)
                .controlSize(.mini)

                if !viewModel.model.isEmpty {
                    Button {
                        isShowingInspector = true
                    } label: {
                        Text(viewModel.model)
                            .font(.system(.caption2, design: .monospaced))
                            .foregroundStyle(palette.mutedFg)
                            .lineLimit(1)
                    }
                    .buttonStyle(.plain)
                }

                Spacer()

                PhotosPicker(selection: $selectedPhoto, matching: .images) {
                    Image(systemName: "paperclip")
                        .foregroundStyle(palette.cyan)
                }
            }
            .padding(.horizontal, 12)

            HStack(alignment: .bottom, spacing: 8) {
                Text("❯")
                    .font(.system(.body, design: .monospaced).bold())
                    .foregroundStyle(palette.cyan)
                    .padding(.bottom, 6)

                TextField(
                    viewModel.isGoalMode ? "Describe goal to run on laptop…" : "Message harness…",
                    text: $viewModel.draftText,
                    axis: .vertical
                )
                .font(.system(.footnote, design: .monospaced))
                .focused($isComposerFocused)
                .lineLimit(1...5)
                .textFieldStyle(.roundedBorder)

                if viewModel.status.isActive {
                    Button {
                        Task { await viewModel.cancelActiveTurn() }
                    } label: {
                        Image(systemName: "stop.circle.fill")
                            .font(.title2)
                            .foregroundStyle(palette.red)
                    }
                } else {
                    Button {
                        isComposerFocused = false
                        Task { await viewModel.sendDraft() }
                    } label: {
                        Image(systemName: "arrow.up.circle.fill")
                            .font(.title2)
                            .foregroundStyle(palette.cyan)
                    }
                    .disabled(viewModel.draftText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && viewModel.pendingImages.isEmpty)
                }
            }
            .padding(.horizontal, 12)
            .padding(.bottom, 8)
        }
        .padding(.top, 6)
        .background(palette.codeBg)
        .overlay(alignment: .top) {
            Rectangle()
                .fill(palette.borderColor)
                .frame(height: 1)
        }
    }
}

private struct TranscriptItemView: View {
    let item: TranscriptItem
    let client: HarnessClient
    let palette: TuiPalette

    var body: some View {
        switch item {
        case .user(let text):
            TuiUserBand(text: text, images: [], client: client, palette: palette)
        case .userWithImages(let text, let images):
            TuiUserBand(text: text, images: images, client: client, palette: palette)
        case .assistant(let text):
            TuiMarkdownView(text: text, palette: palette)
                .padding(.horizontal, 12)
                .padding(.vertical, 2)
        case .reasoning(let text, _):
            TuiReasoningRow(text: text, isLive: false, palette: palette)
        case .toolResult(let kind, let command, let output, let summary, let images):
            ToolResultCard(
                kind: kind,
                command: command,
                output: output,
                summary: summary,
                images: images,
                client: client,
                palette: palette
            )
        case .toolDeclined(let kind, let command):
            HStack(spacing: 6) {
                Text("✗")
                    .foregroundStyle(palette.yellow)
                Text("Declined \(kind.displayName): \(command)")
            }
            .font(.system(.caption, design: .monospaced))
            .foregroundStyle(palette.yellow)
            .padding(.horizontal, 12)
            .padding(.vertical, 6)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(palette.toolErrBg.opacity(0.6))
        case .toolBlocked(let kind, let command, let reason):
            Text("⊘ Blocked (\(kind.displayName)): \(command) — \(reason)")
                .font(.system(.caption, design: .monospaced))
                .foregroundStyle(palette.yellow)
                .padding(.horizontal, 12)
                .padding(.vertical, 6)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(palette.toolErrBg.opacity(0.6))
        case .toolBlockedByHook(let name, let reason):
            Text("⊘ Hook blocked \(name): \(reason)")
                .font(.system(.caption, design: .monospaced))
                .foregroundStyle(palette.yellow)
                .padding(.horizontal, 12)
                .padding(.vertical, 6)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(palette.toolErrBg.opacity(0.6))
        case .compacted(let before, let after):
            Text("─── compacted context: \(before) → \(after) messages ───")
                .font(.system(.caption2, design: .monospaced))
                .foregroundStyle(palette.mutedFg)
                .frame(maxWidth: .infinity, alignment: .center)
                .padding(.vertical, 4)
        case .system(let text):
            Text(text)
                .font(.system(.caption, design: .monospaced))
                .foregroundStyle(palette.mutedFg)
                .padding(.horizontal, 12)
        case .error(let err):
            Text("✗ \(err)")
                .font(.system(.caption, design: .monospaced))
                .foregroundStyle(palette.red)
                .padding(.horizontal, 12)
                .padding(.vertical, 8)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(palette.toolErrBg)
        }
    }
}

private struct TuiUserBand: View {
    let text: String
    let images: [ImageAttachment]
    let client: HarnessClient
    let palette: TuiPalette

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            if !text.isEmpty {
                Text(text)
                    .font(.system(.footnote, design: .monospaced))
                    .textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
            if !images.isEmpty {
                AttachmentStripView(images: images, client: client)
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 10)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(palette.userBg)
    }
}

private struct TuiReasoningRow: View {
    let text: String
    let isLive: Bool
    let palette: TuiPalette
    @State private var isExpanded = false

    private var estTokens: Int {
        max(1, text.count / 4)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Button {
                withAnimation(.easeInOut(duration: 0.15)) {
                    isExpanded.toggle()
                }
            } label: {
                HStack(spacing: 4) {
                    Text(isExpanded || isLive ? "▾" : "▸")
                    Text(isLive ? "Thought (live) · ~\(estTokens) tok" : "Thought · \(text.count) chars (~\(estTokens) tok)")
                    Spacer()
                }
                .font(.system(.caption, design: .monospaced).italic())
                .foregroundStyle(palette.mutedFg)
            }
            .buttonStyle(.plain)

            if isExpanded || isLive {
                Text(text)
                    .font(.system(.caption, design: .monospaced).italic())
                    .foregroundStyle(palette.mutedFg)
                    .textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 2)
    }
}

private struct LiveToolCard: View {
    let tool: LiveToolExecution
    let palette: TuiPalette

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 6) {
                ProgressView()
                    .controlSize(.mini)
                Text(tool.kind.displayName)
                    .font(.system(.caption, design: .monospaced).bold())
                    .foregroundStyle(palette.cyan)
                Text(tool.command)
                    .font(.system(.caption, design: .monospaced))
                    .foregroundStyle(.primary)
                    .lineLimit(1)
            }
            if !tool.output.isEmpty {
                Text(String(tool.output.suffix(1200)))
                    .font(.system(.caption2, design: .monospaced))
                    .foregroundStyle(palette.mutedFg)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(palette.codeBg)
    }
}

private struct ToolResultCard: View {
    let kind: ToolRoute
    let command: String
    let output: ToolOutput
    let summary: String?
    let images: [ImageAttachment]
    let client: HarnessClient
    let palette: TuiPalette
    @State private var isExpanded = false

    private var isSuccess: Bool {
        !output.timedOut && (output.exitCode ?? 0) == 0
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Button {
                withAnimation(.easeInOut(duration: 0.15)) {
                    isExpanded.toggle()
                }
            } label: {
                HStack(spacing: 6) {
                    Text(isSuccess ? "✓" : "✗")
                        .font(.system(.caption, design: .monospaced).bold())
                        .foregroundStyle(isSuccess ? palette.green : palette.red)
                    Text(kind.displayName)
                        .font(.system(.caption, design: .monospaced).bold())
                        .foregroundStyle(palette.cyan)
                    Text(summary ?? command)
                        .font(.system(.caption, design: .monospaced))
                        .foregroundStyle(.primary)
                        .lineLimit(1)
                    Spacer()
                    if let code = output.exitCode, code != 0 {
                        Text("exit \(code)")
                            .font(.system(.caption2, design: .monospaced))
                            .foregroundStyle(palette.red)
                    }
                    Text(isExpanded ? "▾" : "▸")
                        .font(.system(.caption, design: .monospaced))
                        .foregroundStyle(palette.mutedFg)
                }
            }
            .buttonStyle(.plain)

            if isExpanded {
                VStack(alignment: .leading, spacing: 6) {
                    Text("$ \(command)")
                        .font(.system(.caption2, design: .monospaced))
                        .foregroundStyle(palette.mutedFg)
                        .textSelection(.enabled)
                    if !output.stdout.isEmpty {
                        ScrollView(.horizontal, showsIndicators: false) {
                            Text(output.stdout)
                                .font(.system(.caption2, design: .monospaced))
                                .textSelection(.enabled)
                        }
                    }
                    if !output.stderr.isEmpty {
                        ScrollView(.horizontal, showsIndicators: false) {
                            Text(output.stderr)
                                .font(.system(.caption2, design: .monospaced))
                                .foregroundStyle(palette.red)
                                .textSelection(.enabled)
                        }
                    }
                }
                .padding(.top, 2)
            }

            if !images.isEmpty {
                AttachmentStripView(images: images, client: client)
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(isSuccess ? palette.toolOkBg : palette.toolErrBg)
    }
}
