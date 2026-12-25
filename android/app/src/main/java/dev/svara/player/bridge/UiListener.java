package dev.svara.player.bridge;

import android.text.Editable;
import android.text.TextWatcher;
import android.view.View;
import android.widget.CompoundButton;
import android.widget.SeekBar;

/** Multiplexed view listener forwarding tagged events to Rust. */
public final class UiListener implements View.OnClickListener,
        SeekBar.OnSeekBarChangeListener,
        CompoundButton.OnCheckedChangeListener,
        TextWatcher {
    private final long viewId;

    public UiListener(long viewId) {
        this.viewId = viewId;
    }

    @Override
    public void onClick(View v) {
        Native.onUiClick(viewId);
    }

    @Override
    public void onProgressChanged(SeekBar seekBar, int progress, boolean fromUser) {
        if (fromUser) {
            Native.onUiSeek(viewId, progress, true);
        }
    }

    @Override
    public void onStartTrackingTouch(SeekBar seekBar) {
        Native.onSeekDrag(viewId, true);
    }

    @Override
    public void onStopTrackingTouch(SeekBar seekBar) {
        Native.onUiSeek(viewId, seekBar.getProgress(), true);
        Native.onSeekDrag(viewId, false);
    }

    @Override
    public void onCheckedChanged(CompoundButton buttonView, boolean isChecked) {
        Native.onUiToggle(viewId, isChecked);
    }

    @Override
    public void beforeTextChanged(CharSequence s, int start, int count, int after) {}

    @Override
    public void onTextChanged(CharSequence s, int start, int before, int count) {}

    @Override
    public void afterTextChanged(Editable s) {
        Native.onUiText(viewId, s != null ? s.toString() : "");
    }
}
