import SwiftUI

struct ProviderModelPickerView: View {
    @Environment(\.dismiss) private var dismiss
    let client: HarnessClient
    let initialProviders: [ProviderInfo]
    let currentProvider: String?
    let currentModel: String
    let onSelect: (String?, String) -> Void

    @State private var providers: [ProviderInfo] = []
    @State private var isLoading = false
    @State private var errorMessage: String?

    var body: some View {
        NavigationStack {
            List {
                if let errorMessage {
                    Section {
                        Text(errorMessage)
                            .foregroundStyle(.red)
                            .font(.footnote)
                    }
                }

                if isLoading && providers.isEmpty {
                    ProgressView("Loading providers…")
                        .frame(maxWidth: .infinity)
                } else {
                    Section("Choose Provider") {
                        ForEach(providers) { provider in
                            NavigationLink(value: provider) {
                                ProviderRow(
                                    provider: provider,
                                    isCurrent: currentProvider == provider.name
                                )
                            }
                        }
                    }
                }
            }
            .navigationTitle("Provider & Model")
            .navigationBarTitleDisplayMode(.inline)
            .navigationDestination(for: ProviderInfo.self) { provider in
                ModelListPickerView(
                    client: client,
                    provider: provider,
                    currentModel: currentModel
                ) { modelID in
                    onSelect(provider.name, modelID)
                    dismiss()
                }
            }
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }
                }
            }
            .task {
                providers = initialProviders
                if providers.isEmpty {
                    isLoading = true
                    do {
                        providers = try await client.listProviders()
                    } catch {
                        errorMessage = error.localizedDescription
                    }
                    isLoading = false
                }
            }
        }
    }
}

private struct ProviderRow: View {
    let provider: ProviderInfo
    let isCurrent: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 6) {
                Text(provider.name)
                    .font(.headline)
                if provider.isDefault {
                    Text("default")
                        .font(.caption2.bold())
                        .padding(.horizontal, 6)
                        .padding(.vertical, 2)
                        .background(Color.accentColor.opacity(0.18))
                        .foregroundStyle(Color.accentColor)
                        .clipShape(Capsule())
                }
                Text(provider.source)
                    .font(.caption2)
                    .foregroundStyle(.secondary)
                Spacer()
                if !provider.hasCredentials {
                    Image(systemName: "key.slash")
                        .font(.caption)
                        .foregroundStyle(.orange)
                }
                if isCurrent {
                    Image(systemName: "checkmark")
                        .foregroundStyle(.tint)
                }
            }
            Text(provider.baseUrl)
                .font(.caption)
                .foregroundStyle(.secondary)
                .lineLimit(1)
        }
        .padding(.vertical, 2)
    }
}

private struct ModelListPickerView: View {
    let client: HarnessClient
    let provider: ProviderInfo
    let currentModel: String
    let onSelect: (String) -> Void

    @State private var models: [ModelInfo] = []
    @State private var query: String = ""
    @State private var isLoading = true
    @State private var errorMessage: String?

    private var filteredModels: [ModelInfo] {
        let trimmed = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return models }
        let needles = trimmed.lowercased().split(separator: " ")
        return models.filter { model in
            let hay = model.id.lowercased()
            return needles.allSatisfy { hay.contains($0) }
        }
    }

    var body: some View {
        List {
            if let errorMessage {
                Section {
                    Text(errorMessage)
                        .foregroundStyle(.red)
                        .font(.footnote)
                }
            }

            if isLoading {
                HStack(spacing: 10) {
                    ProgressView()
                    Text("Fetching models from \(provider.name)…")
                        .foregroundStyle(.secondary)
                }
            } else if filteredModels.isEmpty {
                ContentUnavailableView.search(text: query)
            } else {
                ForEach(filteredModels) { model in
                    Button {
                        onSelect(model.id)
                    } label: {
                        HStack {
                            VStack(alignment: .leading, spacing: 2) {
                                Text(model.id)
                                    .foregroundStyle(.primary)
                                    .font(.subheadline)
                                Text(formatContextWindow(model.contextWindow))
                                    .font(.caption2)
                                    .foregroundStyle(.secondary)
                            }
                            Spacer()
                            if model.id == currentModel {
                                Image(systemName: "checkmark")
                                    .foregroundStyle(.tint)
                            }
                        }
                    }
                }
            }
        }
        .navigationTitle(provider.name)
        .navigationBarTitleDisplayMode(.inline)
        .searchable(text: $query, placement: .navigationBarDrawer(displayMode: .always), prompt: "Search \(models.count) models")
        .task {
            isLoading = true
            errorMessage = nil
            do {
                models = try await client.listModels(provider: provider.name)
            } catch {
                errorMessage = error.localizedDescription
            }
            isLoading = false
        }
    }

    private func formatContextWindow(_ tokens: UInt64) -> String {
        if tokens >= 1_000_000 {
            return String(format: "%.1fM context", Double(tokens) / 1_000_000.0)
        }
        if tokens >= 1_000 {
            return "\(tokens / 1_000)k context"
        }
        return "\(tokens) tokens"
    }
}
