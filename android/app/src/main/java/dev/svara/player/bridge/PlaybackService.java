package dev.svara.player.bridge;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.media.MediaMetadata;
import android.media.session.MediaSession;
import android.media.AudioAttributes;
import android.media.AudioFocusRequest;
import android.media.AudioManager;
import android.media.session.PlaybackState;
import android.os.Build;
import android.os.IBinder;
import android.os.PowerManager;

public final class PlaybackService extends Service {
    public static final String ACTION_PLAY_PAUSE = "dev.svara.player.action.PLAY_PAUSE";
    public static final String ACTION_PREV = "dev.svara.player.action.PREV";
    public static final String ACTION_NEXT = "dev.svara.player.action.NEXT";

    private static final int NOTIF_ID = 4207;
    private static final String CHANNEL_ID = "svara_playback";

    private static volatile PlaybackService instance;
    private static String lastTitle = "Svara";
    private static String lastArtist = "Ready to play";
    private static String lastAlbum = "";
    private static long lastDurationMs = 0;
    private static long lastPositionMs = 0;
    private static float lastSpeed = 1f;
    private static boolean lastPlaying = false;
    private static byte[] lastArtwork = new byte[0];

    private MediaSession session;
    private NotificationManager notificationManager;
    private AudioManager audioManager;
    private AudioFocusRequest focusRequest;
    private PowerManager.WakeLock wakeLock;
    private android.content.BroadcastReceiver noisyReceiver;
    private boolean pausedByFocusLoss = false;
    private boolean hasAudioFocus = false;

    private final class NoisyReceiver extends android.content.BroadcastReceiver {
        @Override
        public void onReceive(Context context, Intent intent) {
            if (AudioManager.ACTION_AUDIO_BECOMING_NOISY.equals(intent.getAction())) {
                Native.onMediaButton("pause");
            }
        }
    }

    private final class FocusListener implements AudioManager.OnAudioFocusChangeListener {
        @Override
        public void onAudioFocusChange(int focusChange) {
            switch (focusChange) {
                case AudioManager.AUDIOFOCUS_LOSS:
                    pausedByFocusLoss = false;
                    hasAudioFocus = false;
                    releaseWakeLock();
                    Native.onAudioFocus(focusChange);
                    break;
                case AudioManager.AUDIOFOCUS_LOSS_TRANSIENT:
                    pausedByFocusLoss = true;
                    releaseWakeLock();
                    Native.onAudioFocus(focusChange);
                    break;
                case AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK:
                    Native.onAudioFocus(focusChange);
                    break;
                case AudioManager.AUDIOFOCUS_GAIN:
                    acquireWakeLockIfPlaying();
                    Native.onAudioFocus(focusChange);
                    break;
                default:
                    break;
            }
        }
    }

    public static void setAudioPlayingState(boolean playing) {
        PlaybackService s = instance;
        if (s == null) {
            acquireStaticWakeFlag(playing);
            return;
        }
        if (playing) s.acquireAudioFocus();
        else s.abandonAudioFocus();
        s.acquireWakeLockIfPlaying();
    }

    private static boolean wantWakeLock = false;
    private static void acquireStaticWakeFlag(boolean playing) {
        wantWakeLock = playing;
    }

    private boolean acquireAudioFocus() {
        if (audioManager == null) audioManager = (AudioManager) getSystemService(AUDIO_SERVICE);
        if (audioManager == null) return false;
        if (hasAudioFocus && focusRequest != null) return true;
        AudioAttributes attrs = new AudioAttributes.Builder()
                .setUsage(AudioAttributes.USAGE_MEDIA)
                .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                .build();
        focusRequest = new AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
                .setAudioAttributes(attrs)
                .setOnAudioFocusChangeListener(new FocusListener())
                .build();
        int res = audioManager.requestAudioFocus(focusRequest);
        hasAudioFocus = (res == AudioManager.AUDIOFOCUS_REQUEST_GRANTED);
        return hasAudioFocus;
    }

    private void abandonAudioFocus() {
        try {
            if (audioManager != null && focusRequest != null) {
                audioManager.abandonAudioFocusRequest(focusRequest);
            }
        } catch (Exception ignored) {}
        hasAudioFocus = false;
    }

    private void acquireWakeLockIfPlaying() {
        if (lastPlaying || wantWakeLock) {
            try {
                if (wakeLock == null) {
                    PowerManager pm = (PowerManager) getSystemService(POWER_SERVICE);
                    wakeLock = pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "svara:playback");
                    wakeLock.setReferenceCounted(false);
                }
                if (!wakeLock.isHeld()) wakeLock.acquire(30 * 60 * 1000L);
            } catch (Exception ignored) {}
        } else {
            releaseWakeLock();
        }
    }

    private void releaseWakeLock() {
        try {
            if (wakeLock != null && wakeLock.isHeld()) wakeLock.release();
        } catch (Exception ignored) {}
    }

    @Override
    public void onCreate() {
        super.onCreate();
        notificationManager = (NotificationManager) getSystemService(NOTIFICATION_SERVICE);
        NotificationChannel ch = new NotificationChannel(CHANNEL_ID, "Music playback", NotificationManager.IMPORTANCE_LOW);
        ch.setDescription("Now playing controls");
        ch.setShowBadge(false);
        notificationManager.createNotificationChannel(ch);

        session = new MediaSession(this, "SvaraSession");
        session.setFlags(MediaSession.FLAG_HANDLES_MEDIA_BUTTONS | MediaSession.FLAG_HANDLES_TRANSPORT_CONTROLS);
        session.setCallback(new MediaSession.Callback() {
            @Override public void onPlay() { Native.onMediaButton("play"); }
            @Override public void onPause() { Native.onMediaButton("pause"); }
            @Override public void onSkipToNext() { Native.onMediaButton("next"); }
            @Override public void onSkipToPrevious() { Native.onMediaButton("prev"); }
            @Override public void onStop() { Native.onMediaButton("pause"); }
            @Override public void onSeekTo(long pos) { Native.onMediaSeek(pos); }
        });
        session.setActive(true);
        audioManager = (AudioManager) getSystemService(AUDIO_SERVICE);
        noisyReceiver = new NoisyReceiver();
        try {
            registerReceiver(noisyReceiver, new android.content.IntentFilter(AudioManager.ACTION_AUDIO_BECOMING_NOISY));
        } catch (Exception ignored) {}
        instance = this;
        pushMetadataToSession();
        pushPlaybackStateToSession();
        if (lastPlaying) acquireAudioFocus();
        acquireWakeLockIfPlaying();
        startForeground(NOTIF_ID, buildNotification());
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        if (intent != null && intent.getAction() != null) {
            switch (intent.getAction()) {
                case ACTION_PLAY_PAUSE: Native.onMediaButton("toggle"); break;
                case ACTION_PREV: Native.onMediaButton("prev"); break;
                case ACTION_NEXT: Native.onMediaButton("next"); break;
                default: break;
            }
        }
        startForeground(NOTIF_ID, buildNotification());
        return START_STICKY;
    }

    @Override
    public void onDestroy() {
        abandonAudioFocus();
        releaseWakeLock();
        if (noisyReceiver != null) {
            try { unregisterReceiver(noisyReceiver); } catch (Exception ignored) {}
        }
        if (session != null) {
            session.setActive(false);
            session.release();
        }
        instance = null;
        super.onDestroy();
    }

    @Override
    public IBinder onBind(Intent intent) { return null; }

    private void pushMetadataToSession() {
        if (session == null) return;
        MediaMetadata.Builder b = new MediaMetadata.Builder()
                .putString(MediaMetadata.METADATA_KEY_TITLE, lastTitle)
                .putString(MediaMetadata.METADATA_KEY_ARTIST, lastArtist)
                .putString(MediaMetadata.METADATA_KEY_ALBUM, lastAlbum)
                .putLong(MediaMetadata.METADATA_KEY_DURATION, lastDurationMs);
        if (lastArtwork != null && lastArtwork.length > 0) {
            Bitmap raw = BitmapFactory.decodeByteArray(lastArtwork, 0, lastArtwork.length);
            if (raw != null) {
                Bitmap scaled = (raw.getWidth() > 512 || raw.getHeight() > 512)
                        ? Bitmap.createScaledBitmap(raw, Math.min(raw.getWidth(), 512), Math.min(raw.getHeight(), 512), true)
                        : raw;
                b.putBitmap(MediaMetadata.METADATA_KEY_ALBUM_ART, scaled);
                b.putBitmap(MediaMetadata.METADATA_KEY_DISPLAY_ICON, scaled);
            }
        }
        session.setMetadata(b.build());
    }

    private void pushPlaybackStateToSession() {
        if (session == null) return;
        long actions = PlaybackState.ACTION_PLAY | PlaybackState.ACTION_PAUSE | PlaybackState.ACTION_PLAY_PAUSE
                | PlaybackState.ACTION_SKIP_TO_NEXT | PlaybackState.ACTION_SKIP_TO_PREVIOUS
                | PlaybackState.ACTION_STOP | PlaybackState.ACTION_SEEK_TO;
        PlaybackState state = new PlaybackState.Builder()
                .setActions(actions)
                .setState(lastPlaying ? PlaybackState.STATE_PLAYING : PlaybackState.STATE_PAUSED, lastPositionMs, lastSpeed)
                .build();
        session.setPlaybackState(state);
    }

    private PendingIntent servicePending(String action, int reqCode) {
        Intent i = new Intent(this, PlaybackService.class);
        i.setAction(action);
        int flags = PendingIntent.FLAG_UPDATE_CURRENT | (Build.VERSION.SDK_INT >= 23 ? PendingIntent.FLAG_IMMUTABLE : 0);
        return PendingIntent.getService(this, reqCode, i, flags);
    }

    private int iconRes(String name) {
        int id = getResources().getIdentifier(name, "drawable", getPackageName());
        return id != 0 ? id : android.R.drawable.ic_media_play;
    }

    private Notification buildNotification() {
        Intent open = new Intent(this, BridgeActivity.class);
        int piFlags = PendingIntent.FLAG_UPDATE_CURRENT | (Build.VERSION.SDK_INT >= 23 ? PendingIntent.FLAG_IMMUTABLE : 0);
        PendingIntent contentIntent = PendingIntent.getActivity(this, 0, open, piFlags);

        Notification.Builder b = new Notification.Builder(this, CHANNEL_ID)
                .setSmallIcon(iconRes("ic_notification"))
                .setContentTitle(lastTitle)
                .setContentText(lastArtist)
                .setContentIntent(contentIntent)
                .setVisibility(Notification.VISIBILITY_PUBLIC)
                .setOnlyAlertOnce(true)
                .setOngoing(lastPlaying)
                .addAction(iconRes("ic_skip_prev"), "Previous", servicePending(ACTION_PREV, 1))
                .addAction(lastPlaying ? iconRes("ic_pause") : iconRes("ic_play"), lastPlaying ? "Pause" : "Play",
                        servicePending(ACTION_PLAY_PAUSE, 2))
                .addAction(iconRes("ic_skip_next"), "Next", servicePending(ACTION_NEXT, 3));
        if (session != null) {
            Notification.MediaStyle style = new Notification.MediaStyle()
                    .setMediaSession(session.getSessionToken())
                    .setShowActionsInCompactView(0, 1, 2);
            b.setStyle(style);
        }
        return b.build();
    }

    public static boolean isRunning() {
        return instance != null;
    }

    public static void shutdown(Context ctx) {
        try { updatePosition(0, false); } catch (Exception ignored) {}
        try {
            if (ctx != null) ctx.stopService(new Intent(ctx, PlaybackService.class));
        } catch (Exception ignored) {}
    }

    public static boolean startPlaybackService(Context ctx) {
        try {
            Intent i = new Intent(ctx, PlaybackService.class);
            if (Build.VERSION.SDK_INT >= 26) ctx.startForegroundService(i);
            else ctx.startService(i);
            return true;
        } catch (Exception e) {
            return false;
        }
    }

    public static synchronized void update(String title, String artist, String album, long durationMs,
                                           long positionMs, boolean playing, byte[] artwork) {
        lastTitle = title != null ? title : "Svara";
        lastArtist = artist != null ? artist : "";
        lastAlbum = album != null ? album : "";
        lastDurationMs = durationMs;
        lastPositionMs = positionMs;
        lastPlaying = playing;
        if (artwork != null) lastArtwork = artwork;
        PlaybackService s = instance;
        if (s != null) {
            s.pushMetadataToSession();
            s.pushPlaybackStateToSession();
            s.notificationManager.notify(NOTIF_ID, s.buildNotification());
        }
    }

    public static synchronized void updatePosition(long positionMs, boolean playing) {
        lastPositionMs = positionMs;
        lastPlaying = playing;
        wantWakeLock = playing;
        PlaybackService s = instance;
        if (s != null) {
            s.pushPlaybackStateToSession();
            s.acquireWakeLockIfPlaying();
            s.notificationManager.notify(NOTIF_ID, s.buildNotification());
        }
    }
}
