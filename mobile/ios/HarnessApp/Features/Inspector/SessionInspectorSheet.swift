import SwiftUI

struct SessionInspectorSheet: View {
    @Environment(\.dismiss) private var dismiss
    @Bindable var viewModel: ChatViewModel
    @State private var isShowingModelPicker = false

    var body: some View {
        NavigationStack {
            List {
                Section("Session") {
                    LabeledContent("Workspace", value: viewModel.workdir)
                    Button {
                        isShowingModelPicker = true
                    } label: {
                        HStack {
                            VStack(alignment: .leading, spacing: 2) {
                                Text("Provider & Model")
                                    .foregroundStyle(.primary)
                                Text(providerSummary)
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                            }
                            Spacer()
                            Text(viewModel.model)
                                .foregroundStyle(.secondary)
                                .lineLimit(1)
                            Image(systemName: "chevron.right")
                                .font(.caption)
                                .foregroundStyle(.tertiary)
                        }
                    }

                    if viewModel.supportedReasoningEfforts.count > 1 {
                        Picker(
                            "Reasoning Effort",
                            selection: Binding(
                                get: { viewModel.reasoningEffort },
                                set: { effort in
                                    Task { await viewModel.updateReasoningEffort(effort) }
                                }
                            )
                        ) {
                            ForEach(Array(viewModel.supportedReasoningEfforts.enumerated()), id: \.offset) { _, opt in
                                Text(opt?.displayName ?? "Server Default").tag(opt)
                            }
                        }
                    }

                    LabeledContent(
                        "Context",
                        value: "\(viewModel.contextTokens) / \(viewModel.contextWindow) tokens"
                    )
                    if viewModel.sessionCost > 0 {
                        LabeledContent("Cost", value: String(format: "$%.4f", viewModel.sessionCost))
                    }
                    Button("Compact Conversation") {
                        Task { await viewModel.compact() }
                    }
                }

                Section("Tasks (\(viewModel.tasks.items.count))") {
                    if viewModel.tasks.items.isEmpty {
                        Text("No tracked tasks yet.")
                            .foregroundStyle(.secondary)
                    } else {
                        ForEach(viewModel.tasks.items) { task in
                            HStack {
                                Image(systemName: icon(for: task.status))
                                    .foregroundStyle(color(for: task.status))
                                VStack(alignment: .leading) {
                                    Text(task.title)
                                        .font(.subheadline)
                                    if let note = task.note, !note.isEmpty {
                                        Text(note)
                                            .font(.caption)
                                            .foregroundStyle(.secondary)
                                    }
                                }
                            }
                        }
                    }
                }

                if !viewModel.decisions.isEmpty {
                    Section("Decisions (\(viewModel.decisions.count))") {
                        ForEach(viewModel.decisions) { d in
                            VStack(alignment: .leading, spacing: 4) {
                                Text("\(d.id): \(d.decision)")
                                    .font(.subheadline.bold())
                                Text(d.context)
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                            }
                        }
                    }
                }
            }
            .navigationTitle("Inspector")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done") { dismiss() }
                }
            }
            .sheet(isPresented: $isShowingModelPicker) {
                ProviderModelPickerView(
                    client: viewModel.client,
                    initialProviders: viewModel.availableProviders,
                    currentProvider: viewModel.providerName,
                    currentModel: viewModel.model
                ) { provider, model in
                    Task { await viewModel.updateProviderModel(provider: provider, model: model) }
                }
            }
        }
    }

    private var providerSummary: String {
        if let name = viewModel.providerName, !name.isEmpty {
            return name
        }
        return viewModel.baseUrl.isEmpty ? "Default provider" : viewModel.baseUrl
    }

    private func icon(for status: TaskStatus) -> String {
        switch status {
        case .done: "checkmark.circle.fill"
        case .inProgress: "clock.fill"
        case .blocked: "exclamationmark.triangle.fill"
        case .pending: "circle"
        }
    }

    private func color(for status: TaskStatus) -> Color {
        switch status {
        case .done: .green
        case .inProgress: .blue
        case .blocked: .red
        case .pending: .secondary
        }
    }
}
