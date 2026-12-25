package org.flashpilot.dpc;

import android.Manifest;
import android.app.Activity;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.graphics.Color;
import android.hardware.Camera;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.util.Log;
import android.view.Gravity;
import android.view.SurfaceHolder;
import android.view.SurfaceView;
import android.view.View;
import android.widget.Button;
import android.widget.FrameLayout;
import android.widget.TextView;

import com.google.zxing.BarcodeFormat;
import com.google.zxing.BinaryBitmap;
import com.google.zxing.DecodeHintType;
import com.google.zxing.MultiFormatReader;
import com.google.zxing.PlanarYUVLuminanceSource;
import com.google.zxing.Result;
import com.google.zxing.common.HybridBinarizer;

import java.util.ArrayList;
import java.util.EnumMap;
import java.util.List;
import java.util.Map;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.atomic.AtomicBoolean;

/**
 * Camera QR scanner for device-owner provisioning payloads. Uses the
 * framework camera2-in-Java hardware.Camera API and ZXing core (no support
 * libraries, no resources beyond code). Returns the decoded payload in the
 * result Intent extra {@link #EXTRA_QR_PAYLOAD}.
 */
public class QrScanActivity extends Activity implements SurfaceHolder.Callback {

    static final String EXTRA_QR_PAYLOAD = "qr_payload";
    private static final String TAG = "QrScanActivity";
    private static final int REQ_CAMERA = 4211;
    private static final long DECODE_INTERVAL_MS = 250;

    private SurfaceView previewView;
    private SurfaceHolder holder;
    private TextView statusView;
    private Button closeButton;
    private Camera camera;
    private boolean surfaceReady;
    private boolean permissionRequested;
    private final AtomicBoolean running = new AtomicBoolean(false);
    private final AtomicBoolean decoding = new AtomicBoolean(false);
    private final AtomicBoolean delivered = new AtomicBoolean(false);
    private final Handler mainHandler = new Handler(Looper.getMainLooper());
    private ExecutorService decodeExecutor;
    private MultiFormatReader reader;
    private volatile long lastDecodeMs;
    private int previewWidth;
    private int previewHeight;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        decodeExecutor = Executors.newSingleThreadExecutor();
        reader = new MultiFormatReader();
        Map<DecodeHintType, Object> hints = new EnumMap<>(DecodeHintType.class);
        List<BarcodeFormat> formats = new ArrayList<>();
        formats.add(BarcodeFormat.QR_CODE);
        hints.put(DecodeHintType.POSSIBLE_FORMATS, formats);
        hints.put(DecodeHintType.CHARACTER_SET, "UTF-8");
        reader.setHints(hints);

        FrameLayout root = new FrameLayout(this);
        previewView = new SurfaceView(this);
        previewView.getHolder().addCallback(this);
        root.addView(previewView, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT));

        statusView = new TextView(this);
        statusView.setText("Point the camera at the provisioning QR code.\n"
                + "QR codes normally contain a JSON payload starting with '{'.");
        statusView.setTextColor(Color.WHITE);
        statusView.setTextSize(16);
        statusView.setGravity(Gravity.CENTER);
        int pad = (int) (16 * getResources().getDisplayMetrics().density);
        statusView.setPadding(pad, pad, pad, pad);
        statusView.setBackgroundColor(0x99000000);
        FrameLayout.LayoutParams statusLp = new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.WRAP_CONTENT, Gravity.TOP);
        root.addView(statusView, statusLp);

        closeButton = new Button(this);
        closeButton.setText("Close");
        closeButton.setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                finish();
            }
        });
        FrameLayout.LayoutParams btnLp = new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.BOTTOM | Gravity.CENTER_HORIZONTAL);
        btnLp.bottomMargin = pad;
        root.addView(closeButton, btnLp);

        setContentView(root);

        if (checkSelfPermission(Manifest.permission.CAMERA)
                != PackageManager.PERMISSION_GRANTED) {
            permissionRequested = true;
            setStatus("Camera permission is required to scan a QR code. "
                    + "Grant the permission prompt to continue.");
            requestPermissions(new String[]{Manifest.permission.CAMERA}, REQ_CAMERA);
        } else {
            setStatus("Point the camera at the provisioning QR code.");
        }
    }

    @Override
    public void onRequestPermissionsResult(int requestCode, String[] permissions,
                                           int[] grantResults) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults);
        if (requestCode != REQ_CAMERA) {
            return;
        }
        boolean granted = grantResults.length > 0
                && grantResults[0] == PackageManager.PERMISSION_GRANTED;
        if (granted) {
            setStatus("Camera ready. Point it at the provisioning QR code.");
            if (surfaceReady) {
                startCamera();
            }
        } else {
            setStatus("Camera permission denied. Cannot scan a QR code.\n"
                    + "Close this screen and grant Camera permission from "
                    + "Android Settings, then try again.");
        }
    }

    private void setStatus(final String text) {
        mainHandler.post(new Runnable() {
            @Override
            public void run() {
                if (statusView != null) {
                    statusView.setText(text);
                }
            }
        });
    }

    @Override
    public void surfaceCreated(SurfaceHolder surfaceHolder) {
        holder = surfaceHolder;
        surfaceReady = true;
        if (checkSelfPermission(Manifest.permission.CAMERA)
                == PackageManager.PERMISSION_GRANTED) {
            startCamera();
        }
    }

    @Override
    public void surfaceChanged(SurfaceHolder surfaceHolder, int format, int width,
                               int height) {
        holder = surfaceHolder;
        if (camera != null) {
            try {
                camera.setPreviewDisplay(holder);
            } catch (Exception e) {
                Log.w(TAG, "setPreviewDisplay failed", e);
            }
        }
    }

    @Override
    public void surfaceDestroyed(SurfaceHolder surfaceHolder) {
        surfaceReady = false;
        stopCamera();
    }

    private void startCamera() {
        if (camera != null || !surfaceReady || delivered.get()) {
            return;
        }
        try {
            camera = Camera.open();
        } catch (Exception e) {
            camera = null;
            setStatus("Unable to open the camera (" + e.getMessage()
                    + ").\nClose this screen and check that no other app is "
                    + "using it, then try again.");
            return;
        }
        if (camera == null) {
            setStatus("No camera was found on this device. Cannot scan a QR code.");
            return;
        }
        try {
            Camera.Parameters params = camera.getParameters();
            List<Camera.Size> sizes = params.getSupportedPreviewSizes();
            if (sizes != null && !sizes.isEmpty()) {
                Camera.Size chosen = sizes.get(0);
                // Aim for a moderate preview resolution (~640-1280 px wide)
                // so frame decoding stays responsive.
                int bestDelta = Integer.MAX_VALUE;
                for (Camera.Size s : sizes) {
                    int delta = Math.abs(s.width - 960);
                    if (s.width >= 480 && delta < bestDelta) {
                        bestDelta = delta;
                        chosen = s;
                    }
                }
                params.setPreviewSize(chosen.width, chosen.height);
                previewWidth = chosen.width;
                previewHeight = chosen.height;
            } else {
                previewWidth = 640;
                previewHeight = 480;
            }
            List<String> focusModes = params.getSupportedFocusModes();
            if (focusModes != null && focusModes.contains(
                    Camera.Parameters.FOCUS_MODE_CONTINUOUS_PICTURE)) {
                params.setFocusMode(Camera.Parameters.FOCUS_MODE_CONTINUOUS_PICTURE);
            }
            params.setPreviewFormat(android.graphics.ImageFormat.NV21);
            camera.setParameters(params);
            setDisplayOrientation();
            camera.setPreviewDisplay(holder);
            camera.setPreviewCallback(new Camera.PreviewCallback() {
                @Override
                public void onPreviewFrame(byte[] data, Camera cam) {
                    onFrame(data, cam);
                }
            });
            camera.startPreview();
            running.set(true);
        } catch (Exception e) {
            Log.w(TAG, "startCamera failed", e);
            stopCamera();
            setStatus("Camera preview failed (" + e.getMessage()
                    + ").\nClose this screen and try again.");
        }
    }

    private void setDisplayOrientation() {
        if (camera == null) {
            return;
        }
        try {
            Camera.CameraInfo info = new Camera.CameraInfo();
            int cameraId = 0;
            // Find the back camera id matching the opened instance if possible.
            for (int i = 0; i < Camera.getNumberOfCameras(); i++) {
                Camera.getCameraInfo(i, info);
                if (info.facing == Camera.CameraInfo.CAMERA_FACING_BACK) {
                    cameraId = i;
                    break;
                }
            }
            Camera.getCameraInfo(cameraId, info);
            int rotation = getWindowManager().getDefaultDisplay().getRotation();
            int degrees = 0;
            switch (rotation) {
                case android.view.Surface.ROTATION_0: degrees = 0; break;
                case android.view.Surface.ROTATION_90: degrees = 90; break;
                case android.view.Surface.ROTATION_180: degrees = 180; break;
                case android.view.Surface.ROTATION_270: degrees = 270; break;
                default: break;
            }
            int result;
            if (info.facing == Camera.CameraInfo.CAMERA_FACING_FRONT) {
                result = (info.orientation + degrees) % 360;
                result = (360 - result) % 360;
            } else {
                result = (info.orientation - degrees + 360) % 360;
            }
            camera.setDisplayOrientation(result);
        } catch (Exception e) {
            Log.w(TAG, "setDisplayOrientation failed", e);
        }
    }

    private void onFrame(final byte[] data, Camera cam) {
        if (data == null || cam == null || !running.get() || delivered.get()) {
            return;
        }
        long now = System.currentTimeMillis();
        if (now - lastDecodeMs < DECODE_INTERVAL_MS) {
            return;
        }
        if (!decoding.compareAndSet(false, true)) {
            return;
        }
        lastDecodeMs = now;
        int width = previewWidth;
        int height = previewHeight;
        if (width <= 0 || height <= 0) {
            try {
                Camera.Size size = cam.getParameters().getPreviewSize();
                width = size.width;
                height = size.height;
            } catch (Exception e) {
                decoding.set(false);
                return;
            }
        }
        final byte[] copy = data.clone();
        final int fw = width;
        final int fh = height;
        try {
            decodeExecutor.execute(new Runnable() {
                @Override
                public void run() {
                    try {
                        String text = decodeFrame(copy, fw, fh);
                        if (text != null) {
                            deliver(text);
                        }
                    } finally {
                        decoding.set(false);
                    }
                }
            });
        } catch (Exception e) {
            decoding.set(false);
        }
    }

    private String decodeFrame(byte[] data, int width, int height) {
        if (width <= 0 || height <= 0) {
            return null;
        }
        int expected = width * height;
        // NV21: Y plane is the first width*height bytes. Guard short buffers.
        final byte[] yuv = data.length >= expected ? data : java.util.Arrays.copyOf(data, expected);
        try {
            // Try native orientation first.
            String text = decodeLuminance(yuv, width, height);
            if (text != null) {
                return text;
            }
            // Portrait phones deliver landscape preview frames; rotate the
            // Y plane 90 degrees and retry so portrait QRs decode reliably.
            String rotated = decodeLuminance(rotateYuv90(yuv, width, height),
                    height, width);
            if (rotated != null) {
                return rotated;
            }
            return decodeLuminance(rotateYuv270(yuv, width, height),
                    height, width);
        } catch (Exception e) {
            Log.w(TAG, "decode failed", e);
            return null;
        }
    }

    private String decodeLuminance(byte[] yuv, int width, int height) {
        PlanarYUVLuminanceSource source = new PlanarYUVLuminanceSource(
                yuv, width, height, 0, 0, width, height, false);
        try {
            BinaryBitmap bitmap = new BinaryBitmap(new HybridBinarizer(source));
            synchronized (reader) {
                Result result = reader.decodeWithState(bitmap);
                return result != null ? result.getText() : null;
            }
        } catch (com.google.zxing.NotFoundException e) {
            return null;
        } catch (Exception e) {
            Log.w(TAG, "decodeLuminance failed", e);
            return null;
        } finally {
            synchronized (reader) {
                reader.reset();
            }
        }
    }

    /** Rotate the Y plane clockwise 90 degrees, producing a w=oldHeight buffer. */
    private static byte[] rotateYuv90(byte[] yuv, int width, int height) {
        byte[] out = new byte[width * height];
        for (int y = 0; y < height; y++) {
            int row = y * width;
            for (int x = 0; x < width; x++) {
                // old (x, y) -> new (y, width - 1 - x); new width = height
                out[(width - 1 - x) * height + y] = yuv[row + x];
            }
        }
        return out;
    }

    /** Rotate the Y plane counter-clockwise 90 degrees. */
    private static byte[] rotateYuv270(byte[] yuv, int width, int height) {
        byte[] out = new byte[width * height];
        for (int y = 0; y < height; y++) {
            int row = y * width;
            for (int x = 0; x < width; x++) {
                // old (x, y) -> new (height - 1 - y, x)
                out[(height - 1 - y) + x * height] = yuv[row + x];
            }
        }
        return out;
    }

    private void deliver(final String text) {
        if (!delivered.compareAndSet(false, true)) {
            return;
        }
        mainHandler.post(new Runnable() {
            @Override
            public void run() {
                if (isFinishing()) {
                    return;
                }
                setStatus("QR code decoded.");
                stopCamera();
                Intent data = new Intent();
                data.putExtra(EXTRA_QR_PAYLOAD, text);
                setResult(RESULT_OK, data);
                finish();
            }
        });
    }

    private void stopCamera() {
        running.set(false);
        Camera cam = camera;
        camera = null;
        if (cam != null) {
            try {
                cam.setPreviewCallback(null);
            } catch (Exception ignored) {
            }
            try {
                cam.stopPreview();
            } catch (Exception ignored) {
            }
            try {
                cam.release();
            } catch (Exception ignored) {
            }
        }
    }

    @Override
    protected void onPause() {
        super.onPause();
        stopCamera();
    }

    @Override
    protected void onResume() {
        super.onResume();
        if (surfaceReady
                && checkSelfPermission(Manifest.permission.CAMERA)
                == PackageManager.PERMISSION_GRANTED) {
            startCamera();
        }
    }

    @Override
    protected void onDestroy() {
        super.onDestroy();
        stopCamera();
        running.set(false);
        if (decodeExecutor != null) {
            decodeExecutor.shutdownNow();
        }
    }
}
