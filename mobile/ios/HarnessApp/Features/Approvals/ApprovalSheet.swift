import SwiftUI

struct ApprovalSheet: View {
    let approval: PendingApproval
    let onDecision: (ApprovalDecision) -> Void

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    HStack {
                        Label(approval.kind.displayName, systemImage: "exclamationmark.shield.fill")
                            .font(.headline)
                            .foregroundStyle(.orange)
                        Spacer()
                        Text("\(approval.timeoutSecs)s timeout")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }

                    if let warning = approval.warning, !warning.isEmpty {
                        Text(warning)
                            .font(.subheadline)
                            .padding(12)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .background(Color.red.opacity(0.12))
                            .foregroundStyle(.red)
                            .clipShape(RoundedRectangle(cornerRadius: 10))
                    }

                    VStack(alignment: .leading, spacing: 6) {
                        Text("Command")
                            .font(.caption.bold())
                            .foregroundStyle(.secondary)
                        Text(approval.command)
                            .font(.system(.footnote, design: .monospaced))
                            .textSelection(.enabled)
                            .padding(12)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .background(Color(.secondarySystemBackground))
                            .clipShape(RoundedRectangle(cornerRadius: 10))
                    }
                }
                .padding()
            }
            .navigationTitle("Approve Action")
            .navigationBarTitleDisplayMode(.inline)
            .safeAreaInset(edge: .bottom) {
                VStack(spacing: 10) {
                    Button {
                        onDecision(.approve)
                    } label: {
                        Text("Approve Once")
                            .font(.headline)
                            .frame(maxWidth: .infinity)
                            .padding(.vertical, 8)
                    }
                    .buttonStyle(.borderedProminent)

                    HStack(spacing: 10) {
                        Button {
                            onDecision(.approveAll)
                        } label: {
                            Text("Approve All (Auto)")
                                .frame(maxWidth: .infinity)
                                .padding(.vertical, 6)
                        }
                        .buttonStyle(.bordered)

                        Button(role: .destructive) {
                            onDecision(.decline)
                        } label: {
                            Text("Decline")
                                .frame(maxWidth: .infinity)
                                .padding(.vertical, 6)
                        }
                        .buttonStyle(.bordered)
                    }
                }
                .padding()
                .background(.ultraThinMaterial)
            }
        }
        .presentationDetents([.medium, .large])
    }
}

struct ElicitationSheet: View {
    let elicitation: PendingElicitation
    let onReply: (String, String?) -> Void
    @State private var inputText = ""

    var body: some View {
        NavigationStack {
            Form {
                Section("\(elicitation.server) / \(elicitation.tool)") {
                    if let message = elicitation.request.message {
                        Text(message)
                    }
                    if let url = elicitation.request.url {
                        Text(url)
                            .font(.footnote)
                            .foregroundStyle(.blue)
                    }
                }
                Section("Response") {
                    TextField("Enter value", text: $inputText)
                }
                Section {
                    Button("Accept") {
                        onReply("accept", inputText)
                    }
                    .buttonStyle(.borderedProminent)
                    Button("Decline", role: .destructive) {
                        onReply("decline", nil)
                    }
                    Button("Cancel") {
                        onReply("cancel", nil)
                    }
                }
            }
            .scrollDismissesKeyboard(.interactively)
            .navigationTitle("MCP Input Required")
            .navigationBarTitleDisplayMode(.inline)
        }
        .presentationDetents([.medium])
    }
}
