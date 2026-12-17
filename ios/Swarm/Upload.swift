import PhotosUI
import SwiftUI
import UniformTypeIdentifiers

/// A file for an agent or a program on a host. Pictures are drawn anew, so they carry no place
/// and no other details of where they were taken.
struct Upload: Equatable {
    let data: Data
    let ending: String

    init(data: Data, ending: String) {
        self.data = data
        self.ending = ending
    }

    init?(image: UIImage) {
        // Agents scale down what's larger, and a photo is much larger.
        let longest = 2400.0
        let pixels = CGSize(width: image.size.width * image.scale, height: image.size.height * image.scale)
        guard pixels.width > 0, pixels.height > 0 else { return nil }
        let ratio = min(1, longest / max(pixels.width, pixels.height))
        let size = CGSize(width: (pixels.width * ratio).rounded(), height: (pixels.height * ratio).rounded())
        let format = UIGraphicsImageRendererFormat()
        format.scale = 1
        // Drawing also turns a photo taken sideways.
        let drawn = UIGraphicsImageRenderer(size: size, format: format).image { _ in image.draw(in: CGRect(origin: .zero, size: size)) }
        // Text in screenshots stays sharp as PNG; photos would be huge.
        if let png = drawn.pngData(), png.count < 2_000_000 {
            self.init(data: png, ending: "png")
        } else if let jpeg = drawn.jpegData(compressionQuality: 0.85) {
            self.init(data: jpeg, ending: "jpg")
        } else {
            return nil
        }
    }

    /// A file from the Files app or a drop. Pictures are treated as above.
    init?(file: URL) {
        let open = file.startAccessingSecurityScopedResource()
        defer { if open { file.stopAccessingSecurityScopedResource() } }
        let size = (try? file.resourceValues(forKeys: [.fileSizeKey]))?.fileSize ?? 0
        guard size <= 32 << 20, let data = try? Data(contentsOf: file) else { return nil }
        if UTType(filenameExtension: file.pathExtension)?.conforms(to: .image) == true, let image = UIImage(data: data) {
            self.init(image: image)
        } else {
            self.init(data: data, ending: file.pathExtension)
        }
    }
}

/// The button that sends a photo or file, and what it opens.
struct AttachMenu: View {
    let send: ([Upload]) -> Void
    @State private var choosing = false
    @State private var picking = false
    @State private var photographing = false
    @State private var picked: [PhotosPickerItem] = []

    var body: some View {
        Menu("Send a Photo or File", systemImage: "photo.badge.plus") {
            Button("Photo Library", systemImage: "photo.on.rectangle") { choosing = true }
            if UIImagePickerController.isSourceTypeAvailable(.camera) {
                Button("Take Photo", systemImage: "camera") { photographing = true }
            }
            Button("Files", systemImage: "folder") { picking = true }
        }
        .photosPicker(isPresented: $choosing, selection: $picked, maxSelectionCount: 5, matching: .images)
        .fileImporter(isPresented: $picking, allowedContentTypes: [.item], allowsMultipleSelection: true) { result in
            if case .success(let urls) = result { send(urls.compactMap(Upload.init(file:))) }
        }
        .fullScreenCover(isPresented: $photographing) {
            Camera { image in
                photographing = false
                if let upload = image.flatMap(Upload.init(image:)) { send([upload]) }
            }
            .ignoresSafeArea()
        }
        .onChange(of: picked) { _, items in
            guard !items.isEmpty else { return }
            picked = []
            Task {
                var files: [Upload] = []
                for item in items {
                    if let data = try? await item.loadTransferable(type: Data.self), let image = UIImage(data: data),
                       let upload = Upload(image: image) { files.append(upload) }
                }
                send(files)
            }
        }
    }
}

private struct Camera: UIViewControllerRepresentable {
    let done: (UIImage?) -> Void

    func makeCoordinator() -> Coordinator { Coordinator(done) }

    func makeUIViewController(context: Context) -> UIImagePickerController {
        let camera = UIImagePickerController()
        camera.sourceType = .camera
        camera.delegate = context.coordinator
        return camera
    }

    func updateUIViewController(_: UIImagePickerController, context: Context) {}

    final class Coordinator: NSObject, UIImagePickerControllerDelegate, UINavigationControllerDelegate {
        let done: (UIImage?) -> Void
        init(_ done: @escaping (UIImage?) -> Void) { self.done = done }

        func imagePickerController(_: UIImagePickerController, didFinishPickingMediaWithInfo info: [UIImagePickerController.InfoKey: Any]) {
            done(info[.originalImage] as? UIImage)
        }

        func imagePickerControllerDidCancel(_: UIImagePickerController) { done(nil) }
    }
}
