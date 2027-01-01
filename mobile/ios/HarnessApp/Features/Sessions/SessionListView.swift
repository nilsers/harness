import SwiftUI

struct SessionListView: View {
    @Bindable var coordinator: AppCoordinator
    @State private var isShowingNewSession = false
    @State private var isShowingSettings = false

    var body: some View {
        NavigationStack {
            List {
                if let err = coordinator.errorMessage {
                    Section {
                        Text(err)
                            .foregroundStyle(.red)
                            .font(.footnote)
                    }
                }

                if coordinator.sessions.isEmpty && !coordinator.isLoading {
                    ContentUnavailableView(
                        "No Sessions Yet",
                        systemImage: "terminal",
                        description: Text("Tap + to start an agent session on \(coordinator.serverHostname.isEmpty ? "your laptop" : coordinator.serverHostname).")
                    )
                } else {
                    ForEach(coordinator.sessions) { session in
                        NavigationLink(value: session.id) {
                            SessionRow(session: session)
                        }
                        .swipeActions(edge: .trailing, allowsFullSwipe: true) {
                            Button(role: .destructive) {
                                Task { await coordinator.deleteSession(id: session.id) }
                            } label: {
                                Label("Delete", systemImage: "trash")
                            }
                        }
                    }
                }
            }
            .navigationTitle(coordinator.serverHostname.isEmpty ? "Harness" : coordinator.serverHostname)
            .navigationDestination(for: String.self) { sessionID in
                if let client = coordinator.client {
                    ChatView(
                        viewModel: ChatViewModel(
                            sessionID: sessionID,
                            client: client,
                            availableProviders: coordinator.providers,
                            availableModels: coordinator.models
                        )
                    )
                }
            }
            .refreshable {
                await coordinator.refreshAll()
            }
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    Button {
                        isShowingSettings = true
                    } label: {
                        Image(systemName: "gearshape")
                    }
                }
                ToolbarItem(placement: .topBarTrailing) {
                    Button {
                        isShowingNewSession = true
                    } label: {
                        Image(systemName: "plus")
                    }
                }
            }
            .sheet(isPresented: $isShowingNewSession) {
                NewSessionSheet(coordinator: coordinator)
            }
            .sheet(isPresented: $isShowingSettings) {
                ServerSettingsSheet(coordinator: coordinator)
            }
        }
    }
}

private struct SessionRow: View {
    let session: SessionSummary

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack {
                Text(session.title)
                    .font(.headline)
                    .lineLimit(1)
                Spacer()
                StatusBadge(status: session.status, pendingApprovals: session.pendingApprovals)
            }
            HStack(spacing: 8) {
                Label(session.workspaceName, systemImage: "folder")
                Text("•")
                Text(session.model)
                    .lineLimit(1)
            }
            .font(.caption)
            .foregroundStyle(.secondary)
        }
        .padding(.vertical, 2)
    }
}

struct StatusBadge: View {
    let status: SessionStatus
    let pendingApprovals: Int

    var body: some View {
        if pendingApprovals > 0 || status == .awaitingApproval {
            Text("Approve (\(max(1, pendingApprovals)))")
                .font(.caption2.bold())
                .padding(.horizontal, 8)
                .padding(.vertical, 3)
                .background(Color.orange.opacity(0.2))
                .foregroundStyle(.orange)
                .clipShape(Capsule())
        } else if status.isActive {
            Text(status.label)
                .font(.caption2.bold())
                .padding(.horizontal, 8)
                .padding(.vertical, 3)
                .background(Color.blue.opacity(0.18))
                .foregroundStyle(.blue)
                .clipShape(Capsule())
        }
    }
}

private struct NewSessionSheet: View {
    @Environment(\.dismiss) private var dismiss
    @Bindable var coordinator: AppCoordinator
    @State private var selectedWorkdir: String = ""
    @State private var selectedProvider: String?
    @State private var selectedModel: String = ""
    @State private var selectedMode: ExecutionMode = .confirm
    @State private var isShowingModelPicker = false
    @State private var isCreating = false

    var body: some View {
        NavigationStack {
            Form {
                Section("Laptop Workspace") {
                    if coordinator.workspaces.isEmpty {
                        TextField("Directory path on laptop", text: $selectedWorkdir)
                            .textInputAutocapitalization(.never)
                            .autocorrectionDisabled()
                    } else {
                        Picker("Project", selection: $selectedWorkdir) {
                            Text("Default").tag("")
                            ForEach(coordinator.workspaces) { ws in
                                Label(ws.name, systemImage: ws.isGitRepo ? "chevron.left.forwardslash.chevron.right" : "folder")
                                    .tag(ws.path)
                            }
                        }
                    }
                }

                Section("Agent Configuration") {
                    Picker("Execution Mode", selection: $selectedMode) {
                        ForEach(ExecutionMode.allCases) { mode in
                            Text(mode.displayName).tag(mode)
                        }
                    }

                    if coordinator.client != nil {
                        Button {
                            isShowingModelPicker = true
                        } label: {
                            HStack {
                                Text("Provider & Model")
                                    .foregroundStyle(.primary)
                                Spacer()
                                Text(selectionSummary)
                                    .foregroundStyle(.secondary)
                                    .lineLimit(1)
                                Image(systemName: "chevron.right")
                                    .font(.caption)
                                    .foregroundStyle(.tertiary)
                            }
                        }
                    }
                }
            }
            .navigationTitle("New Session")
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Start") {
                        Task {
                            isCreating = true
                            let workdir = selectedWorkdir.isEmpty ? nil : selectedWorkdir
                            let model = selectedModel.isEmpty ? nil : selectedModel
                            _ = await coordinator.createSession(
                                workdir: workdir,
                                provider: selectedProvider,
                                model: model,
                                mode: selectedMode
                            )
                            isCreating = false
                            dismiss()
                        }
                    }
                    .disabled(isCreating)
                }
            }
            .sheet(isPresented: $isShowingModelPicker) {
                if let client = coordinator.client {
                    ProviderModelPickerView(
                        client: client,
                        initialProviders: coordinator.providers,
                        currentProvider: selectedProvider,
                        currentModel: selectedModel
                    ) { provider, model in
                        selectedProvider = provider
                        selectedModel = model
                    }
                }
            }
        }
    }

    private var selectionSummary: String {
        switch (selectedProvider, selectedModel.isEmpty) {
        case (let p?, false): "\(p) / \(selectedModel)"
        case (let p?, true): "\(p) (default)"
        case (nil, false): selectedModel
        case (nil, true): "Laptop default"
        }
    }
}

private struct ServerSettingsSheet: View {
    @Environment(\.dismiss) private var dismiss
    @Bindable var coordinator: AppCoordinator

    var body: some View {
        NavigationStack {
            Form {
                if let creds = coordinator.credentials {
                    Section("Connected Laptop") {
                        LabeledContent("Host", value: coordinator.serverHostname.isEmpty ? creds.name : coordinator.serverHostname)
                        LabeledContent("URL", value: creds.baseURL)
                    }
                }
                Section {
                    Button("Unpair Laptop", role: .destructive) {
                        coordinator.disconnect()
                        dismiss()
                    }
                }
            }
            .navigationTitle("Connection")
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done") { dismiss() }
                }
            }
        }
    }
}
