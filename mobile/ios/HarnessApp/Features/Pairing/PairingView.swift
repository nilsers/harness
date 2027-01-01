import AVFoundation
import SwiftUI

struct PairingView: View {
    @Bindable var coordinator: AppCoordinator
    @State private var serverURL = "https://"
    @State private var token = ""
    @State private var laptopName = "My Mac"
    @State private var isShowingScanner = false
    @State private var isConnecting = false
    @State private var localError: String?

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    Button {
                        isShowingScanner = true
                    } label: {
                        Label("Scan Pairing QR Code", systemImage: "qrcode.viewfinder")
                            .font(.headline)
                            .frame(maxWidth: .infinity)
                            .padding(.vertical, 6)
                    }
                    .buttonStyle(.borderedProminent)
                    .listRowInsets(EdgeInsets(top: 12, leading: 16, bottom: 12, trailing: 16))
                } header: {
                    Text("Quick Pair")
                } footer: {
                    Text("Run `harness serve pair` on your laptop to display a QR code over Tailscale HTTPS.")
                }

                Section("Manual Connection") {
                    TextField("Tailscale URL (https://mac.ts.net)", text: $serverURL)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .keyboardType(.URL)
                    SecureField("Bearer Token", text: $token)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                    TextField("Laptop Name", text: $laptopName)
                }

                if let err = localError ?? coordinator.errorMessage {
                    Section {
                        Text(err)
                            .foregroundStyle(.red)
                            .font(.footnote)
                    }
                }

                Section {
                    Button {
                        Task { await connectManually() }
                    } label: {
                        if isConnecting {
                            ProgressView()
                                .frame(maxWidth: .infinity)
                        } else {
                            Text("Connect to Laptop")
                                .frame(maxWidth: .infinity)
                        }
                    }
                    .disabled(isConnecting || serverURL.trimmingCharacters(in: .whitespaces).isEmpty || token.trimmingCharacters(in: .whitespaces).isEmpty)
                }
            }
            .scrollDismissesKeyboard(.interactively)
            .navigationTitle("Pair Harness")
            .sheet(isPresented: $isShowingScanner) {
                NavigationStack {
                    QRScannerView { scanned in
                        isShowingScanner = false
                        handleScannedPayload(scanned)
                    }
                    .navigationTitle("Scan QR Code")
                    .toolbar {
                        ToolbarItem(placement: .cancellationAction) {
                            Button("Cancel") { isShowingScanner = false }
                        }
                    }
                }
            }
        }
    }

    private func handleScannedPayload(_ raw: String) {
        guard let data = raw.data(using: .utf8),
              let payload = try? JSONDecoder().decode(PairingPayload.self, from: data)
        else {
            localError = "Unrecognized QR code. Run `harness serve pair` on your laptop."
            return
        }
        serverURL = payload.url
        token = payload.token
        laptopName = payload.name
        Task { await connectManually() }
    }

    private func connectManually() async {
        isConnecting = true
        localError = nil
        defer { isConnecting = false }
        let creds = ServerCredentials(
            baseURL: serverURL.trimmingCharacters(in: .whitespacesAndNewlines),
            token: token.trimmingCharacters(in: .whitespacesAndNewlines),
            name: laptopName.isEmpty ? "Laptop" : laptopName
        )
        do {
            try await coordinator.pair(with: creds)
        } catch {
            localError = error.localizedDescription
        }
    }
}

struct QRScannerView: UIViewControllerRepresentable {
    let onScan: @MainActor (String) -> Void

    func makeUIViewController(context: Context) -> QRScannerController {
        let vc = QRScannerController()
        vc.onScan = onScan
        return vc
    }

    func updateUIViewController(_ uiViewController: QRScannerController, context: Context) {}
}

final class QRScannerController: UIViewController, AVCaptureMetadataOutputObjectsDelegate {
    var onScan: (@MainActor (String) -> Void)?
    private let session = AVCaptureSession()
    private var hasDelivered = false

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = .black

        guard let device = AVCaptureDevice.default(for: .video),
              let input = try? AVCaptureDeviceInput(device: device),
              session.canAddInput(input)
        else {
            let label = UILabel()
            label.text = "Camera unavailable on this device.\nUse Manual Connection instead."
            label.textColor = .white
            label.numberOfLines = 0
            label.textAlignment = .center
            label.translatesAutoresizingMaskIntoConstraints = false
            view.addSubview(label)
            NSLayoutConstraint.activate([
                label.centerXAnchor.constraint(equalTo: view.centerXAnchor),
                label.centerYAnchor.constraint(equalTo: view.centerYAnchor),
                label.leadingAnchor.constraint(greaterThanOrEqualTo: view.leadingAnchor, constant: 24),
                label.trailingAnchor.constraint(lessThanOrEqualTo: view.trailingAnchor, constant: -24),
            ])
            return
        }

        session.addInput(input)
        let output = AVCaptureMetadataOutput()
        if session.canAddOutput(output) {
            session.addOutput(output)
            output.setMetadataObjectsDelegate(self, queue: .main)
            output.metadataObjectTypes = [.qr]
        }

        let preview = AVCaptureVideoPreviewLayer(session: session)
        preview.frame = view.layer.bounds
        preview.videoGravity = .resizeAspectFill
        view.layer.addSublayer(preview)

        session.startRunning()
    }

    override func viewWillDisappear(_ animated: Bool) {
        super.viewWillDisappear(animated)
        if session.isRunning {
            session.stopRunning()
        }
    }

    nonisolated func metadataOutput(
        _ output: AVCaptureMetadataOutput,
        didOutput metadataObjects: [AVMetadataObject],
        from connection: AVCaptureConnection
    ) {
        let value = (metadataObjects.first as? AVMetadataMachineReadableCodeObject)?.stringValue
        guard let value else { return }
        Task { @MainActor [weak self] in
            guard let self, !self.hasDelivered else { return }
            self.hasDelivered = true
            self.session.stopRunning()
            self.onScan?(value)
        }
    }
}
