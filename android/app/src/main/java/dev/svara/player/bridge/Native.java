package dev.svara.player.bridge;

/**
 * Single JNI entry surface. All application logic lives in Rust (`libsvara_android.so`).
 */
public final class Native {
    private Native() {}

    static {
        System.loadLibrary("svara_android");
    }

    public static native void onCreate(BridgeActivity activity, String filesDir, String cacheDir, String externalMusicDir);
    public static native void onResume();
    public static native void onPause();
    public static native void onDestroy();
    public static native void onUiTick();
    public static native boolean onBackPressedNative();

    public static native void onUiClick(long viewId);
    public static native void onUiText(long viewId, String text);
    public static native void onUiSeek(long viewId, int progress, boolean fromUser);
    public static native void onSeekDrag(long viewId, boolean dragging);
    public static native void onUiToggle(long viewId, boolean checked);

    public static native void onActivityResult(int requestCode, int resultCode, android.content.Intent data);
    public static native void onRequestPermissionsResult(int requestCode, String[] permissions, int[] grantResults);

    public static native boolean onShouldIntercept(String url);
    public static native boolean onShouldOverrideUrl(String url);
    public static native void onPageStarted(String url);
    public static native void onPageFinished(String url);
    public static native void onWebMessage(String message);

    public static native void onMediaButton(String action);
    public static native void onMediaSeek(long positionMs);
    public static native void onAudioFocus(int focusChange);
    public static native void onViewIntent(String uriString);
}
