package dev.svara.player.bridge;

import android.webkit.JavascriptInterface;

public final class JsBridge {
    @JavascriptInterface
    public void postMessage(String message) {
        Native.onWebMessage(message);
    }
}
