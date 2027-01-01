import SwiftUI
import UIKit

struct AttachmentStripView: View {
    let images: [ImageAttachment]
    let client: HarnessClient
    @State private var expandedImage: ExpandedImageItem?

    var body: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 8) {
                ForEach(images) { attachment in
                    AttachmentThumbnailView(attachment: attachment, client: client) { uiImage in
                        expandedImage = ExpandedImageItem(attachment: attachment, image: uiImage)
                    }
                }
            }
        }
        .sheet(item: $expandedImage) { item in
            FullScreenImageSheet(item: item)
        }
    }
}

private struct ExpandedImageItem: Identifiable {
    let attachment: ImageAttachment
    let image: UIImage
    var id: String { attachment.id }
}

private struct AttachmentThumbnailView: View {
    let attachment: ImageAttachment
    let client: HarnessClient
    let onTap: (UIImage) -> Void

    @State private var image: UIImage?
    @State private var failed = false

    var body: some View {
        Group {
            if let image {
                Button {
                    onTap(image)
                } label: {
                    Image(uiImage: image)
                        .resizable()
                        .scaledToFill()
                        .frame(width: 180, height: 135)
                        .clipped()
                        .clipShape(RoundedRectangle(cornerRadius: 10))
                        .overlay(
                            RoundedRectangle(cornerRadius: 10)
                                .stroke(Color.primary.opacity(0.1), lineWidth: 1)
                        )
                }
                .buttonStyle(.plain)
            } else if failed {
                VStack(spacing: 4) {
                    Image(systemName: "photo.badge.exclamationmark")
                        .foregroundStyle(.secondary)
                    Text(attachment.label)
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }
                .frame(width: 140, height: 100)
                .background(Color(.tertiarySystemBackground))
                .clipShape(RoundedRectangle(cornerRadius: 10))
            } else {
                ProgressView()
                    .frame(width: 140, height: 100)
                    .background(Color(.tertiarySystemBackground))
                    .clipShape(RoundedRectangle(cornerRadius: 10))
            }
        }
        .task(id: attachment.id) {
            do {
                let data = try await client.fetchAttachment(id: attachment.id, format: attachment.format)
                if let decoded = UIImage(data: data) {
                    image = decoded
                } else {
                    failed = true
                }
            } catch {
                failed = true
            }
        }
    }
}

private struct FullScreenImageSheet: View {
    @Environment(\.dismiss) private var dismiss
    let item: ExpandedImageItem
    @State private var scale: CGFloat = 1.0
    @State private var lastScale: CGFloat = 1.0

    var body: some View {
        NavigationStack {
            GeometryReader { proxy in
                ScrollView([.horizontal, .vertical], showsIndicators: false) {
                    Image(uiImage: item.image)
                        .resizable()
                        .scaledToFit()
                        .frame(
                            width: proxy.size.width * scale,
                            height: proxy.size.height * scale
                        )
                        .frame(
                            minWidth: proxy.size.width,
                            minHeight: proxy.size.height
                        )
                }
                .simultaneousGesture(
                    MagnifyGesture()
                        .onChanged { value in
                            scale = max(1.0, min(lastScale * value.magnification, 5.0))
                        }
                        .onEnded { _ in
                            lastScale = scale
                        }
                )
                .onTapGesture(count: 2) {
                    withAnimation(.easeInOut(duration: 0.2)) {
                        if scale > 1.0 {
                            scale = 1.0
                            lastScale = 1.0
                        } else {
                            scale = 2.5
                            lastScale = 2.5
                        }
                    }
                }
            }
            .background(Color.black)
            .navigationTitle(item.attachment.label)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Done") { dismiss() }
                }
                ToolbarItem(placement: .topBarTrailing) {
                    ShareLink(
                        item: Image(uiImage: item.image),
                        preview: SharePreview(item.attachment.label, image: Image(uiImage: item.image))
                    )
                }
            }
        }
    }
}
