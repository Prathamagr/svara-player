package dev.svara.player.bridge;

import android.content.ContentResolver;
import android.content.ContentUris;
import android.content.ContentValues;
import android.content.Context;
import android.database.Cursor;
import android.media.MediaScannerConnection;
import android.net.Uri;
import android.os.Build;
import android.os.Environment;
import android.os.ParcelFileDescriptor;
import android.provider.DocumentsContract;
import android.provider.MediaStore;
import android.provider.OpenableColumns;
import org.json.JSONArray;
import org.json.JSONObject;

import java.io.BufferedInputStream;
import java.io.BufferedOutputStream;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;
import java.util.HashMap;
import java.util.HashSet;
import java.util.LinkedHashMap;

/** OS I/O plumbing only; parsing, ranking and state live in Rust. */
public final class AndroidTools {
    private AndroidTools() {}

    public static String queryAudioJson(Context ctx) {
        JSONArray arr = new JSONArray();
        Uri collection = MediaStore.Audio.Media.EXTERNAL_CONTENT_URI;
        String[] projection = {
                MediaStore.Audio.AudioColumns._ID,
                MediaStore.Audio.AudioColumns.DATA,
                MediaStore.Audio.AudioColumns.DISPLAY_NAME,
                MediaStore.Audio.AudioColumns.DURATION,
                MediaStore.Audio.AudioColumns.SIZE,
                MediaStore.Audio.AudioColumns.DATE_ADDED,
                MediaStore.Audio.AudioColumns.DATE_MODIFIED,
                MediaStore.Audio.AudioColumns.TITLE,
                MediaStore.Audio.AudioColumns.ARTIST,
                MediaStore.Audio.AudioColumns.ALBUM
        };
        String selection = MediaStore.Audio.AudioColumns.IS_MUSIC + " != 0 OR " +
                MediaStore.Audio.AudioColumns.DATA + " LIKE '%.mp3'";
        Cursor c = null;
        try {
            c = ctx.getContentResolver().query(collection, projection, selection, null,
                    MediaStore.Audio.AudioColumns.DATE_ADDED + " DESC");
            if (c == null) return arr.toString();
            int iId = c.getColumnIndexOrThrow(MediaStore.Audio.AudioColumns._ID);
            int iData = c.getColumnIndex(MediaStore.Audio.AudioColumns.DATA);
            int iName = c.getColumnIndex(MediaStore.Audio.AudioColumns.DISPLAY_NAME);
            int iDur = c.getColumnIndex(MediaStore.Audio.AudioColumns.DURATION);
            int iSize = c.getColumnIndex(MediaStore.Audio.AudioColumns.SIZE);
            int iAdded = c.getColumnIndex(MediaStore.Audio.AudioColumns.DATE_ADDED);
            int iMod = c.getColumnIndex(MediaStore.Audio.AudioColumns.DATE_MODIFIED);
            int iTitle = c.getColumnIndex(MediaStore.Audio.AudioColumns.TITLE);
            int iArtist = c.getColumnIndex(MediaStore.Audio.AudioColumns.ARTIST);
            int iAlbum = c.getColumnIndex(MediaStore.Audio.AudioColumns.ALBUM);
            while (c.moveToNext()) {
                try {
                    long id = c.getLong(iId);
                    JSONObject o = new JSONObject();
                    o.put("id", id);
                    o.put("uri", ContentUris.withAppendedId(collection, id).toString());
                    o.put("path", iData >= 0 ? c.getString(iData) : "");
                    o.put("file_name", iName >= 0 ? c.getString(iName) : "");
                    o.put("duration_ms", iDur >= 0 ? c.getLong(iDur) : 0L);
                    o.put("size_bytes", iSize >= 0 ? c.getLong(iSize) : 0L);
                    o.put("date_added", iAdded >= 0 ? c.getLong(iAdded) : 0L);
                    o.put("date_modified", iMod >= 0 ? c.getLong(iMod) : 0L);
                    o.put("title", iTitle >= 0 ? c.getString(iTitle) : "");
                    o.put("artist", iArtist >= 0 ? c.getString(iArtist) : "");
                    o.put("album", iAlbum >= 0 ? c.getString(iAlbum) : "");
                    arr.put(o);
                } catch (Exception ignored) {
                    // skip malformed row, keep scanning
                }
            }
        } catch (Exception e) {
            return "{\"error\":\"" + e.getClass().getSimpleName() + "\"}";
        } finally {
            if (c != null) c.close();
        }
        return arr.toString();
    }

    public static int openContentFd(Context ctx, String uriStr) {
        try {
            ParcelFileDescriptor pfd = ctx.getContentResolver().openFileDescriptor(Uri.parse(uriStr), "r");
            if (pfd == null) return -1;
            return pfd.detachFd();
        } catch (Exception e) {
            return -1;
        }
    }

    public static String readUriToCacheFile(Context ctx, String uriStr) {
        Cursor c = null;
        String display = "import_" + System.currentTimeMillis();
        try {
            c = ctx.getContentResolver().query(Uri.parse(uriStr), null, null, null, null);
            if (c != null && c.moveToFirst()) {
                int idx = c.getColumnIndex(OpenableColumns.DISPLAY_NAME);
                if (idx >= 0) {
                    String d = c.getString(idx);
                    if (d != null && !d.isEmpty()) display = d;
                }
            }
        } catch (Exception ignored) {} finally {
            if (c != null) c.close();
        }
        display = display.replaceAll("[^A-Za-z0-9._-]", "_");
        File dir = new File(ctx.getCacheDir(), "imports");
        if (!dir.exists()) dir.mkdirs();
        File out = new File(dir, System.currentTimeMillis() + "_" + display);
        InputStream in = null;
        OutputStream fos = null;
        try {
            in = ctx.getContentResolver().openInputStream(Uri.parse(uriStr));
            if (in == null) return "";
            fos = new BufferedOutputStream(new FileOutputStream(out));
            byte[] buf = new byte[65536];
            int n;
            long total = 0;
            while ((n = in.read(buf)) != -1) {
                fos.write(buf, 0, n);
                total += n;
                if (total > 1024L * 1024L * 512L) throw new IOException("File too large");
            }
            fos.flush();
            return out.getAbsolutePath();
        } catch (Exception e) {
            return "";
        } finally {
            try { if (in != null) in.close(); } catch (Exception ignored) {}
            try { if (fos != null) fos.close(); } catch (Exception ignored) {}
        }
    }

    public static String treeUriToFsPath(String uriStr) {
        try {
            Uri u = Uri.parse(uriStr);
            String docId = DocumentsContract.getTreeDocumentId(u);
            if (docId == null) return "";
            String[] parts = docId.split(":", 2);
            if (parts.length == 2) {
                if (parts[0].equals("primary")) {
                    return Environment.getExternalStorageDirectory().getAbsolutePath() + "/" + parts[1];
                }
                return "/storage/" + parts[0] + "/" + parts[1];
            }
        } catch (Exception ignored) {}
        return "";
    }

    public static String exportFileToUri(Context ctx, String srcPath, String destUriStr) {
        try {
            ParcelFileDescriptor pfd = ctx.getContentResolver().openFileDescriptor(Uri.parse(destUriStr), "rwt");
            OutputStream out;
            FileOutputStream fos = null;
            if (pfd != null) {
                fos = new FileOutputStream(pfd.getFileDescriptor());
                out = fos;
            } else {
                out = ctx.getContentResolver().openOutputStream(Uri.parse(destUriStr), "wt");
            }
            if (out == null) return "Could not open destination";
            FileInputStream in = new FileInputStream(new File(srcPath));
            byte[] buf = new byte[32768];
            int n;
            while ((n = in.read(buf)) != -1) out.write(buf, 0, n);
            in.close();
            out.flush();
            out.close();
            return "ok";
        } catch (Exception e) {
            return "Export failed: " + e.getMessage();
        }
    }

    public static String insertMp3ToMusicLibrary(Context ctx, String srcFilePath, String displayName) {
        String safe = displayName == null ? "track.mp3" : new File(displayName).getName();
        safe = safe.replaceAll("[\\\\/:*?\"<>|]", "_").trim();
        if (safe.isEmpty()) safe = "track.mp3";
        if (!safe.toLowerCase().endsWith(".mp3")) safe = safe + ".mp3";
        displayName = safe;
        File src = new File(srcFilePath);
        if (!src.exists()) return "Source file missing";
        if (Build.VERSION.SDK_INT >= 29) {
            Uri collection = MediaStore.Audio.Media.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY);
            ContentValues values = new ContentValues();
            values.put(MediaStore.Audio.Media.DISPLAY_NAME, displayName);
            values.put(MediaStore.Audio.Media.MIME_TYPE, "audio/mpeg");
            values.put(MediaStore.Audio.Media.RELATIVE_PATH, Environment.DIRECTORY_MUSIC + File.separator + "Svara");
            values.put(MediaStore.Audio.Media.IS_PENDING, 1);
            Uri item = null;
            try {
                item = ctx.getContentResolver().insert(collection, values);
                if (item == null) return "MediaStore insert failed";
                OutputStream out = ctx.getContentResolver().openOutputStream(item, "wt");
                FileInputStream in = new FileInputStream(src);
                byte[] buf = new byte[65536];
                int n;
                while ((n = in.read(buf)) != -1) out.write(buf, 0, n);
                in.close();
                out.flush();
                out.close();
                values.clear();
                values.put(MediaStore.Audio.Media.IS_PENDING, 0);
                ctx.getContentResolver().update(item, values, null, null);
                src.delete();
                return item.toString();
            } catch (Exception e) {
                if (item != null) {
                    try { ctx.getContentResolver().delete(item, null, null); } catch (Exception ignored) {}
                }
                return "Save failed: " + e.getMessage();
            }
        } else {
            File dir = new File(Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_MUSIC), "Svara");
            if (!dir.exists()) dir.mkdirs();
            File dest = new File(dir, displayName);
            int idx = 1;
            while (dest.exists()) {
                String stem = displayName.replaceFirst("\\.mp3$", "");
                dest = new File(dir, stem + " (" + (idx++) + ").mp3");
            }
            try {
                InputStream in = new BufferedInputStream(new FileInputStream(src));
                OutputStream out = new BufferedOutputStream(new FileOutputStream(dest));
                byte[] buf = new byte[65536];
                int n;
                while ((n = in.read(buf)) != -1) out.write(buf, 0, n);
                in.close();
                out.close();
                src.delete();
                MediaScannerConnection.scanFile(ctx, new String[]{dest.getAbsolutePath()}, new String[]{"audio/mpeg"}, null);
                return Uri.fromFile(dest).toString();
            } catch (Exception e) {
                return "Save failed: " + e.getMessage();
            }
        }
    }

    public static byte[] loadArtworkThumb(Context ctx, String uriStr, int maxPx) {
        try {
            if (Build.VERSION.SDK_INT >= 29) {
                android.graphics.Bitmap bmp = ctx.getContentResolver().loadThumbnail(
                        Uri.parse(uriStr), new android.util.Size(maxPx, maxPx), null);
                if (bmp == null) return new byte[0];
                java.io.ByteArrayOutputStream bos = new java.io.ByteArrayOutputStream();
                bmp.compress(android.graphics.Bitmap.CompressFormat.JPEG, 80, bos);
                bmp.recycle();
                return bos.toByteArray();
            }
        } catch (Exception ignored) {}
        return new byte[0];
    }

    public static boolean hasAudioPermission(Context ctx) {
        try {
            if (Build.VERSION.SDK_INT >= 33) {
                return ctx.checkSelfPermission(android.Manifest.permission.READ_MEDIA_AUDIO)
                        == android.content.pm.PackageManager.PERMISSION_GRANTED;
            }
            return ctx.checkSelfPermission(android.Manifest.permission.READ_EXTERNAL_STORAGE)
                    == android.content.pm.PackageManager.PERMISSION_GRANTED;
        } catch (Exception e) {
            return false;
        }
    }

    private static void putStr(Cursor c, JSONObject o, String key, String col) {
        try {
            int i = c.getColumnIndex(col);
            if (i >= 0) {
                String v = c.getString(i);
                if (v != null) o.put(key, v);
            }
        } catch (Exception ignored) {}
    }

    private static void putLong(Cursor c, JSONObject o, String key, String col) {
        try {
            int i = c.getColumnIndex(col);
            if (i >= 0) o.put(key, c.getLong(i));
        } catch (Exception ignored) {}
    }

    private static JSONObject metaFromCursor(Cursor c, boolean local) {
        try {
            JSONObject m = new JSONObject();
            putStr(c, m, "path", "_data");
            putStr(c, m, "content_uri", "content_uri");
            putStr(c, m, "title", "title");
            putStr(c, m, "artist", "artist");
            putStr(c, m, "album", "album");
            long rawDuration = 0;
            int iDur = c.getColumnIndex("duration");
            if (iDur >= 0) rawDuration = c.getLong(iDur);
            long durationMs = rawDuration <= 0 ? 0 : (rawDuration < 10000 ? rawDuration * 1000 : rawDuration);
            m.put("duration_ms", durationMs);
            putLong(c, m, "size_bytes", "_size");
            long rawAdded = 0;
            int iAdded = c.getColumnIndex("date_added");
            if (iAdded >= 0) rawAdded = c.getLong(iAdded);
            long addedUnix = rawAdded <= 0 ? 0 : (rawAdded >= 10000000000L ? rawAdded / 1000 : rawAdded);
            m.put("date_added", addedUnix);
            if (!local) putStr(c, m, "global_id", "global_id");
            return m;
        } catch (Exception e) {
            return null;
        }
    }

    /**
     * Live read of Xiaomi Music's exported private provider (verified on com.miui.player 4.36).
     * No root needed when the ROM keeps the provider accessible; callers must handle
     * {"available":false,...} gracefully and fall back to backup/DB import.
     */
    public static String queryXiaomiProviderJson(Context ctx) {
        JSONObject result = new JSONObject();
        ContentResolver cr = ctx.getContentResolver();
        Cursor c = null;
        try {
            // 1) Local scanned library metadata: scanned_audios._id -> MIUI global_id "1$<id>"
            HashMap<String, JSONObject> scanned = new HashMap<>();
            try {
                c = cr.query(Uri.parse("content://com.miui.player.private/scanned_audios"), null, null, null, null);
                if (c != null) {
                    int iId = c.getColumnIndex("_id");
                    while (c.moveToNext() && scanned.size() < 100000) {
                        if (iId < 0) break;
                        JSONObject m = metaFromCursor(c, true);
                        if (m != null) scanned.put("1$" + c.getLong(iId), m);
                    }
                }
            } catch (Exception ignored) {
            } finally {
                if (c != null) { try { c.close(); } catch (Exception ign2) {} c = null; }
            }

            // 2) Online/other metadata: audios keyed by global_id ("3$..." for online tracks)
            HashMap<String, JSONObject> audios = new HashMap<>();
            try {
                c = cr.query(Uri.parse("content://com.miui.player.private/audios"), null, null, null, null);
                if (c != null) {
                    int iGid = c.getColumnIndex("global_id");
                    while (c.moveToNext() && audios.size() < 50000) {
                        if (iGid < 0) break;
                        String gid = c.getString(iGid);
                        if (gid == null || gid.isEmpty() || audios.containsKey(gid)) continue;
                        JSONObject m = metaFromCursor(c, false);
                        if (m != null) audios.put(gid, m);
                    }
                }
            } catch (Exception ignored) {
            } finally {
                if (c != null) { try { c.close(); } catch (Exception ign2) {} c = null; }
            }

            // 3) $download$ playlist membership date_member_added -> true download/add date
            HashMap<String, Long> downloadDates = new HashMap<>();
            try {
                HashSet<Long> ids = new HashSet<>();
                ids.add(96L);
                c = cr.query(Uri.parse("content://com.miui.player.private/playlists"), null, null, null, null);
                if (c != null) {
                    int iId = c.getColumnIndex("_id");
                    int iName = c.getColumnIndex("name");
                    while (c.moveToNext()) {
                        if (iId >= 0 && iName >= 0 && "$download$".equals(c.getString(iName))) ids.add(c.getLong(iId));
                    }
                }
                if (c != null) { c.close(); c = null; }
                for (Long pid : ids) {
                    try {
                        c = cr.query(Uri.parse("content://com.miui.player.private/playlists_audio_map/" + pid + "/members"), null, null, null, null);
                        if (c != null) {
                            int iG = c.getColumnIndex("audio_global_id");
                            int iD = c.getColumnIndex("date_member_added");
                            while (c.moveToNext()) {
                                if (iG < 0 || iD < 0) break;
                                String g = c.getString(iG);
                                long d = c.getLong(iD);
                                if (d > 100000000000L) d /= 1000;
                                if (g != null && d > 0) {
                                    Long prev = downloadDates.get(g);
                                    if (prev == null || d < prev) downloadDates.put(g, d);
                                }
                            }
                        }
                    } catch (Exception ignored) {
                    } finally {
                        if (c != null) { try { c.close(); } catch (Exception ign2) {} c = null; }
                    }
                }
            } catch (Exception ignored) {
                if (c != null) { try { c.close(); } catch (Exception ign2) {} c = null; }
            }

            // 4) play_history including soft-deleted rows (Xiaomi caps active history at 200)
            LinkedHashMap<String, long[]> hist = new LinkedHashMap<>();
            String[] uris = {
                    "content://com.miui.player.private/play_history?exclude_delete=false",
                    "content://com.miui.player.private/play_history"
            };
            Exception lastErr = null;
            for (String u : uris) {
                try {
                    c = cr.query(Uri.parse(u), null, null, null, null);
                    if (c == null) continue;
                    int iG = c.getColumnIndex("global_id");
                    int iP = c.getColumnIndex("play_count");
                    int iD = c.getColumnIndex("date_added");
                    if (iG < 0 || iP < 0) { c.close(); c = null; continue; }
                    while (c.moveToNext()) {
                        String gid = c.getString(iG);
                        if (gid == null || gid.isEmpty()) continue;
                        long plays = c.getLong(iP);
                        long ts = iD >= 0 ? c.getLong(iD) : 0L;
                        if (ts > 100000000000L) ts /= 1000;
                        long[] cur = hist.get(gid);
                        if (cur == null) hist.put(gid, new long[]{Math.max(0, plays), ts});
                        else { cur[0] = Math.max(cur[0], Math.max(0, plays)); cur[1] = Math.max(cur[1], ts); }
                    }
                    c.close();
                    c = null;
                    if (!hist.isEmpty()) { lastErr = null; break; }
                } catch (Exception e) {
                    lastErr = e;
                    if (c != null) { try { c.close(); } catch (Exception ign2) {} c = null; }
                }
            }
            if (hist.isEmpty() && lastErr != null) throw lastErr;

            JSONArray rows = new JSONArray();
            int emitted = 0;
            for (java.util.Map.Entry<String, long[]> e : hist.entrySet()) {
                String gid = e.getKey();
                long plays = e.getValue()[0];
                long lastPlayed = e.getValue()[1];
                if (plays <= 0) continue;
                JSONObject meta = scanned.get(gid);
                if (meta == null) meta = audios.get(gid);
                if (meta == null) continue;
                String title = meta.optString("title", "");
                String path = meta.optString("path", "");
                if (title.isEmpty() && path.isEmpty()) continue;
                JSONObject row = new JSONObject(meta.toString());
                row.put("global_id", gid);
                row.put("play_count", plays);
                row.put("last_played_unix", lastPlayed > 0 ? lastPlayed : JSONObject.NULL);
                Long dl = downloadDates.get(gid);
                long added = dl != null ? dl : meta.optLong("date_added", 0L);
                row.put("date_added_unix", added > 0 ? added : JSONObject.NULL);
                row.remove("date_added");
                rows.put(row);
                if (++emitted >= 20000) break;
            }
            result.put("available", true);
            result.put("rows", rows);
            return result.toString();
        } catch (Throwable t) {
            try {
                result.put("available", false);
                result.put("error", t.getClass().getSimpleName() + ": " + String.valueOf(t.getMessage()));
            } catch (Exception ignored) {}
            return result.toString();
        }
    }

    private static final class RoundedOutline extends android.view.ViewOutlineProvider {
        private final float radius;
        RoundedOutline(float r) { this.radius = r; }
        @Override
        public void getOutline(android.view.View view, android.graphics.Outline outline) {
            int w = view.getWidth();
            int h = view.getHeight();
            if (w <= 0 || h <= 0 || radius <= 0f) {
                outline.setEmpty();
                return;
            }
            float r = Math.min(radius, Math.min(w, h) / 2f);
            outline.setRoundRect(0, 0, w, h, r);
        }
    }

    public static void roundCorners(android.view.View view, float radiusPx) {
        if (view == null) return;
        view.setOutlineProvider(new RoundedOutline(radiusPx));
        view.setClipToOutline(true);
    }

    public static boolean isAllFilesAccessGranted() {
        try {
            if (Build.VERSION.SDK_INT >= 30) return Environment.isExternalStorageManager();
            return true;
        } catch (Exception e) {
            return false;
        }
    }
}
