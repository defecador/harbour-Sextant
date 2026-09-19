.pragma library

// Signal-Android's brand palette, kept fixed regardless of the device's
// Sailfish Ambience so the app reads as "Signal" rather than whatever
// accent colour happens to be active.
var ACCENT = "#2C6BED"
var ACCENT_PRESSED = "#2657C0"

var BUBBLE_INCOMING_LIGHT = "#E4E6EA"
var BUBBLE_INCOMING_DARK = "#2C2C2E"

var TEXT_ON_ACCENT = "#FFFFFF"
var TEXT_ON_ACCENT_DIM = "#B3FFFFFF" // ARGB: ~70% opacity, for secondary text on the accent bubble

function outboundBubble(pressed) {
    return pressed ? ACCENT_PRESSED : ACCENT
}

function inboundBubble(isLightOnDark, pressed) {
    var base = isLightOnDark ? BUBBLE_INCOMING_DARK : BUBBLE_INCOMING_LIGHT
    return pressed ? Qt.darker(base, isLightOnDark ? 1.25 : 1.08) : base
}
