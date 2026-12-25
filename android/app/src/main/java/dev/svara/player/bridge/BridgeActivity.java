package dev.svara.player.bridge;

import android.Manifest;
import android.app.Activity;
import android.content.Intent;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageManager;
import android.graphics.Color;
import android.os.Build;
import android.os.Bundle;
import android.os.Environment;
import android.os.Handler;
import android.os.Looper;
import android.provider.MediaStore;
import android.view.View;
import android.view.ViewGroup;
import android.view.Window;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.CookieManager;
import android.widget.FrameLayout;
import android.widget.LinearLayout;

/**
 * Minimal ART host. All widget trees are built and owned from Rust.
 */
public final class BridgeActivity extends Activity {
    private FrameLayout rootFrame;
    private LinearLayout topBar;
    private FrameLayout middleFrame;
    private FrameLayout nativeScreensFrame;
    private FrameLayout miniPlayerContainer;
    private LinearLayout bottomNav;
    private FrameLayout nowPlayingContainer;
    private FrameLayout modalContainer;
    private WebView webView;

    private final Handler uiHandler = new Handler(Looper.getMainLooper());
    private final Runnable ticker = new Runnable() {
        @Override
        public void run() {
            Native.onUiTick();
            uiHandler.postDelayed(this, 500);
        }
    };

    public static final int RC_PICK_XIAOMI_DB = 4101;
    public static final int RC_PICK_HISTORY_FILE = 4102;
    public static final int RC_PICK_TREE = 4103;
    public static final int RC_EXPORT_BACKUP = 4104;
    public static final int RC_REQUEST_PERMISSIONS = 4200;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        Window w = getWindow();
        w.setStatusBarColor(Color.parseColor("#0B0B10"));
        w.setNavigationBarColor(Color.parseColor("#0B0B10"));

        rootFrame = new FrameLayout(this);
        LinearLayout column = new LinearLayout(this);
        column.setOrientation(LinearLayout.VERTICAL);
        column.setBackgroundColor(Color.parseColor("#0B0B10"));

        topBar = new LinearLayout(this);
        topBar.setOrientation(LinearLayout.VERTICAL);
        column.addView(topBar, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        middleFrame = new FrameLayout(this);
        nativeScreensFrame = new FrameLayout(this);
        nativeScreensFrame.setLayoutParams(new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT));

        webView = new WebView(this);
        configureWebView(webView);
        middleFrame.addView(webView, new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT));
        middleFrame.addView(nativeScreensFrame, new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT));
        column.addView(middleFrame, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f));

        miniPlayerContainer = new FrameLayout(this);
        column.addView(miniPlayerContainer, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        bottomNav = new LinearLayout(this);
        bottomNav.setOrientation(LinearLayout.HORIZONTAL);
        bottomNav.setBackgroundColor(Color.parseColor("#0E0E15"));
        column.addView(bottomNav, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        rootFrame.addView(column, new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT));

        nowPlayingContainer = new FrameLayout(this);
        nowPlayingContainer.setBackgroundColor(Color.parseColor("#0E0E17"));
        nowPlayingContainer.setVisibility(View.GONE);
        rootFrame.addView(nowPlayingContainer, new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT));

        modalContainer = new FrameLayout(this);
        modalContainer.setBackgroundColor(Color.argb(185, 5, 5, 10));
        modalContainer.setVisibility(View.GONE);
        rootFrame.addView(modalContainer, new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT));

        setContentView(rootFrame);

        String extMusic = "";
        java.io.File ext = getExternalFilesDir(Environment.DIRECTORY_MUSIC);
        if (ext != null) extMusic = ext.getAbsolutePath();

        Native.onCreate(this, getFilesDir().getAbsolutePath(), getCacheDir().getAbsolutePath(), extMusic);
        setHomeMode(false);
        Intent launchIntent = getIntent();
        if (launchIntent != null && Intent.ACTION_VIEW.equals(launchIntent.getAction()) && launchIntent.getData() != null) {
            Native.onViewIntent(launchIntent.getData().toString());
        }
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        if (intent != null && Intent.ACTION_VIEW.equals(intent.getAction()) && intent.getData() != null) {
            Native.onViewIntent(intent.getData().toString());
        }
    }

    private void configureWebView(WebView wv) {
        WebSettings s = wv.getSettings();
        s.setJavaScriptEnabled(true);
        s.setDomStorageEnabled(true);
        s.setMediaPlaybackRequiresUserGesture(false);
        s.setBuiltInZoomControls(false);
        s.setDisplayZoomControls(false);
        s.setSupportZoom(false);
        s.setLoadWithOverviewMode(true);
        s.setUseWideViewPort(true);
        s.setAllowFileAccess(false);
        s.setAllowContentAccess(false);
        if (Build.VERSION.SDK_INT >= 21) {
            s.setMixedContentMode(WebSettings.MIXED_CONTENT_NEVER_ALLOW);
        }
        // Strip the WebView marker from UA so YouTube Music login flows accept standard Chrome mobile UA.
        String ua = s.getUserAgentString();
        if (ua != null) {
            ua = ua.replace("Version/4.0", "").replace("; wv", "");
            ua = ua.replace(") AppleWebKit", ") AppleWebKit");
            s.setUserAgentString(ua.replaceAll("\\s+", " ").trim());
        }
        CookieManager cm = CookieManager.getInstance();
        cm.setAcceptCookie(true);
        if (Build.VERSION.SDK_INT >= 21) cm.setAcceptThirdPartyCookies(wv, true);
        wv.setBackgroundColor(Color.parseColor("#0B0B10"));
        wv.setWebViewClient(new BridgeWebViewClient());
        wv.addJavascriptInterface(new JsBridge(), "SvaraBridge");
        if ((getApplicationInfo().flags & ApplicationInfo.FLAG_DEBUGGABLE) != 0) {
            WebView.setWebContentsDebuggingEnabled(true);
        }
    }

    @Override
    protected void onResume() {
        super.onResume();
        if (webView != null) webView.onResume();
        Native.onResume();
        uiHandler.removeCallbacks(ticker);
        uiHandler.postDelayed(ticker, 500);
    }

    @Override
    protected void onPause() {
        uiHandler.removeCallbacks(ticker);
        Native.onPause();
        if (webView != null) {
            try { webView.onPause(); } catch (Exception ignored) {}
        }
        super.onPause();
    }

    @Override
    protected void onDestroy() {
        uiHandler.removeCallbacks(ticker);
        Native.onDestroy();
        if (webView != null) {
            try { webView.destroy(); } catch (Exception ignored) {}
        }
        super.onDestroy();
    }

    @Override
    public void onBackPressed() {
        if (!Native.onBackPressedNative()) {
            super.onBackPressed();
        }
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        Native.onActivityResult(requestCode, resultCode, data);
    }

    @Override
    public void onRequestPermissionsResult(int requestCode, String[] permissions, int[] grantResults) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults);
        Native.onRequestPermissionsResult(requestCode, permissions, grantResults);
    }

    public WebView getWebView() { return webView; }
    public LinearLayout getTopBar() { return topBar; }
    public FrameLayout getNativeScreensFrame() { return nativeScreensFrame; }
    public FrameLayout getMiniPlayerContainer() { return miniPlayerContainer; }
    public LinearLayout getBottomNav() { return bottomNav; }
    public FrameLayout getNowPlayingContainer() { return nowPlayingContainer; }
    public FrameLayout getModalContainer() { return modalContainer; }
    public void setModalVisible(boolean visible) {
        modalContainer.setVisibility(visible ? View.VISIBLE : View.GONE);
        if (visible) modalContainer.bringToFront();
    }

    public void setHomeMode(boolean home) {
        runOnUiThread(() -> {
            if (home) {
                nativeScreensFrame.setVisibility(View.GONE);
                webView.setVisibility(View.VISIBLE);
                webView.bringToFront();
            } else {
                webView.setVisibility(View.GONE);
                nativeScreensFrame.setVisibility(View.VISIBLE);
                nativeScreensFrame.bringToFront();
            }
        });
    }

    public void setNowPlayingVisible(boolean visible) {
        nowPlayingContainer.setVisibility(visible ? View.VISIBLE : View.GONE);
        if (visible) nowPlayingContainer.bringToFront();
    }

    public void launchPicker(int requestCode, String mime, String title) {
        Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT);
        intent.addCategory(Intent.CATEGORY_OPENABLE);
        intent.setType(mime);
        startActivityForResult(Intent.createChooser(intent, title), requestCode);
    }

    public void launchTreePicker() {
        Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT_TREE);
        intent.addCategory(Intent.CATEGORY_DEFAULT);
        startActivityForResult(intent, RC_PICK_TREE);
    }

    public void launchBackupExport() {
        Intent intent = new Intent(Intent.ACTION_CREATE_DOCUMENT);
        intent.addCategory(Intent.CATEGORY_OPENABLE);
        intent.setType("application/json");
        intent.putExtra(Intent.EXTRA_TITLE, "svara-play-history-backup.json");
        startActivityForResult(intent, RC_EXPORT_BACKUP);
    }

    public void requestAudioPermissions() {
        if (Build.VERSION.SDK_INT >= 33) {
            boolean needAudio = checkSelfPermission(Manifest.permission.READ_MEDIA_AUDIO) != PackageManager.PERMISSION_GRANTED;
            boolean needNotif = checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED;
            if (needAudio || needNotif) {
                java.util.List<String> list = new java.util.ArrayList<>();
                if (needAudio) list.add(Manifest.permission.READ_MEDIA_AUDIO);
                if (needNotif) list.add(Manifest.permission.POST_NOTIFICATIONS);
                requestPermissions(list.toArray(new String[0]), RC_REQUEST_PERMISSIONS);
                return;
            }
        } else {
            if (checkSelfPermission(Manifest.permission.READ_EXTERNAL_STORAGE) != PackageManager.PERMISSION_GRANTED) {
                requestPermissions(new String[]{Manifest.permission.READ_EXTERNAL_STORAGE}, RC_REQUEST_PERMISSIONS);
            }
        }
    }

    public void openAllFilesAccessSettings() {
        if (Build.VERSION.SDK_INT < 30) {
            openUrlExternal("https://developer.android.com/training/data-storage/manage-all-files");
            return;
        }
        try {
            Intent intent = new Intent(android.provider.Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION);
            intent.setData(android.net.Uri.parse("package:" + getPackageName()));
            startActivity(intent);
        } catch (Exception e) {
            try {
                startActivity(new Intent(android.provider.Settings.ACTION_MANAGE_ALL_FILES_ACCESS_PERMISSION));
            } catch (Exception ignored) {}
        }
    }

    public void openUrlExternal(String url) {
        try {
            Intent i = new Intent(Intent.ACTION_VIEW, android.net.Uri.parse(url));
            i.addCategory(Intent.CATEGORY_BROWSABLE);
            startActivity(i);
        } catch (Exception ignored) {}
    }
}
