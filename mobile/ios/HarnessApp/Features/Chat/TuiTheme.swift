import SwiftUI

struct TuiPalette: Sendable {
    let cyan: Color
    let green: Color
    let yellow: Color
    let red: Color
    let magenta: Color
    let blue: Color
    let userBg: Color
    let toolOkBg: Color
    let toolErrBg: Color
    let codeBg: Color
    let inlineCodeBg: Color
    let mutedFg: Color
    let borderColor: Color
    let canvasBg: Color
    let headingFg: [Color]
    let headingBg: [Color]

    static func forScheme(_ scheme: ColorScheme) -> TuiPalette {
        scheme == .dark ? .dark : .light
    }

    static let dark = TuiPalette(
        cyan: Color(red: 0.48, green: 0.88, blue: 0.96),
        green: Color(red: 0.52, green: 0.88, blue: 0.56),
        yellow: Color(red: 0.96, green: 0.85, blue: 0.45),
        red: Color(red: 0.96, green: 0.48, blue: 0.48),
        magenta: Color(red: 0.86, green: 0.58, blue: 0.96),
        blue: Color(red: 0.52, green: 0.74, blue: 0.98),
        userBg: Color(red: 40 / 255, green: 44 / 255, blue: 56 / 255),
        toolOkBg: Color(red: 28 / 255, green: 44 / 255, blue: 24 / 255),
        toolErrBg: Color(red: 52 / 255, green: 26 / 255, blue: 28 / 255),
        codeBg: Color(red: 24 / 255, green: 27 / 255, blue: 36 / 255),
        inlineCodeBg: Color(red: 38 / 255, green: 43 / 255, blue: 56 / 255),
        mutedFg: Color(white: 0.62),
        borderColor: Color(white: 0.24),
        canvasBg: Color(red: 16 / 255, green: 18 / 255, blue: 24 / 255),
        headingFg: [
            Color(red: 0.52, green: 0.74, blue: 0.98),
            Color(red: 0.48, green: 0.88, blue: 0.96),
            Color(red: 0.52, green: 0.88, blue: 0.56),
            Color(red: 0.96, green: 0.85, blue: 0.45),
            Color(red: 0.86, green: 0.58, blue: 0.96),
            Color(red: 0.48, green: 0.88, blue: 0.96),
        ],
        headingBg: [
            Color(red: 32 / 255, green: 42 / 255, blue: 68 / 255),
            Color(red: 24 / 255, green: 48 / 255, blue: 56 / 255),
            Color(red: 26 / 255, green: 48 / 255, blue: 36 / 255),
            Color(red: 52 / 255, green: 44 / 255, blue: 24 / 255),
            Color(red: 48 / 255, green: 30 / 255, blue: 54 / 255),
            Color(red: 36 / 255, green: 38 / 255, blue: 46 / 255),
        ]
    )

    static let light = TuiPalette(
        cyan: Color(red: 0.0, green: 0.48, blue: 0.58),
        green: Color(red: 0.12, green: 0.52, blue: 0.22),
        yellow: Color(red: 0.62, green: 0.44, blue: 0.0),
        red: Color(red: 0.78, green: 0.16, blue: 0.18),
        magenta: Color(red: 0.58, green: 0.18, blue: 0.68),
        blue: Color(red: 0.12, green: 0.38, blue: 0.78),
        userBg: Color(red: 235 / 255, green: 238 / 255, blue: 244 / 255),
        toolOkBg: Color(red: 226 / 255, green: 242 / 255, blue: 224 / 255),
        toolErrBg: Color(red: 248 / 255, green: 226 / 255, blue: 226 / 255),
        codeBg: Color(red: 236 / 255, green: 239 / 255, blue: 244 / 255),
        inlineCodeBg: Color(red: 224 / 255, green: 229 / 255, blue: 238 / 255),
        mutedFg: Color(white: 0.42),
        borderColor: Color(white: 0.80),
        canvasBg: Color(red: 250 / 255, green: 251 / 255, blue: 253 / 255),
        headingFg: [
            Color(red: 0.12, green: 0.38, blue: 0.78),
            Color(red: 0.0, green: 0.48, blue: 0.58),
            Color(red: 0.12, green: 0.52, blue: 0.22),
            Color(red: 0.62, green: 0.44, blue: 0.0),
            Color(red: 0.58, green: 0.18, blue: 0.68),
            Color(red: 0.0, green: 0.48, blue: 0.58),
        ],
        headingBg: [
            Color(red: 222 / 255, green: 233 / 255, blue: 252 / 255),
            Color(red: 220 / 255, green: 242 / 255, blue: 246 / 255),
            Color(red: 224 / 255, green: 244 / 255, blue: 228 / 255),
            Color(red: 250 / 255, green: 240 / 255, blue: 214 / 255),
            Color(red: 244 / 255, green: 226 / 255, blue: 248 / 255),
            Color(red: 234 / 255, green: 236 / 255, blue: 242 / 255),
        ]
    )

    func headingForeground(level: Int) -> Color {
        let idx = max(0, min(level - 1, headingFg.count - 1))
        return headingFg[idx]
    }

    func headingBackground(level: Int) -> Color {
        let idx = max(0, min(level - 1, headingBg.count - 1))
        return headingBg[idx]
    }
}
