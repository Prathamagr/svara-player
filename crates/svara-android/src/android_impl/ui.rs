use jni::objects::{GlobalRef, JClass, JIntArray, JObject, JString, JValue};
use jni::sys::{jfloat, jint, jlong};
use jni::JNIEnv;
use std::collections::HashMap;

pub type Jr<T> = jni::errors::Result<T>;

pub const fn c(argb: u32) -> i32 {
    argb as i32
}

pub mod palette {
    use super::c;
    pub const BG: i32 = c(0xFF0B0B10);
    pub const SURFACE: i32 = c(0xFF14141D);
    pub const CARD: i32 = c(0xFF1C1C28);
    pub const ELEVATED: i32 = c(0xFF252534);
    pub const STROKE: i32 = c(0xFF2C2C3E);
    pub const ACCENT: i32 = c(0xFFFF4E6D);
    pub const ACCENT_SOFT: i32 = c(0xFF3A1F2B);
    pub const VIOLET: i32 = c(0xFF9B5CFF);
    pub const VIOLET_SOFT: i32 = c(0xFF281E40);
    pub const TEXT: i32 = c(0xFFF7F7FA);
    pub const SUB: i32 = c(0xFFA6A6B8);
    pub const MUTED: i32 = c(0xFF76768A);
    pub const GREEN: i32 = c(0xFF39D98A);
    pub const GREEN_SOFT: i32 = c(0xFF153528);
    pub const AMBER: i32 = c(0xFFFFB84D);
    pub const TRANSPARENT: i32 = c(0x00000000);
    pub const SCRIM: i32 = c(0xAA08080E);
}

#[derive(Clone, Copy)]
pub enum Dim {
    Match,
    Wrap,
    Dp(f32),
}

impl Dim {
    pub fn px(self, d: f32) -> i32 {
        match self {
            Dim::Match => -1,
            Dim::Wrap => -2,
            Dim::Dp(v) => (v * d).round() as i32,
        }
    }
}

pub struct Ui<'env, 'local> {
    pub env: &'env mut JNIEnv<'local>,
    pub ctx: GlobalRef,
    pub density: f32,
    bold_typeface: Option<GlobalRef>,
    res_cache: HashMap<String, i32>,
}

impl<'env, 'local> Ui<'env, 'local> {
    pub fn new(env: &'env mut JNIEnv<'local>, ctx: GlobalRef) -> Jr<Self> {
        let density = {
            let res = env.call_method(ctx.as_obj(), "getResources", "()Landroid/content/res/Resources;", &[])?.l()?;
            let dm = env.call_method(&res, "getDisplayMetrics", "()Landroid/util/DisplayMetrics;", &[])?.l()?;
            env.get_field(&dm, "density", "F")?.f()? as f32
        };
        let tf = env.get_static_field("android/graphics/Typeface", "DEFAULT_BOLD", "Landroid/graphics/Typeface;")?.l()?;
        let bold_typeface = Some(env.new_global_ref(tf)?);
        Ok(Self { env, ctx, density, bold_typeface, res_cache: HashMap::new() })
    }

    pub fn dp(&self, v: f32) -> i32 {
        (v * self.density).round() as i32
    }

    pub fn global(&mut self, obj: &JObject<'_>) -> Jr<GlobalRef> {
        self.env.new_global_ref(obj)
    }

    pub fn jstr(&mut self, s: &str) -> Jr<JObject<'local>> {
        let js: JString<'local> = self.env.new_string(s)?;
        Ok(js.into())
    }

    fn listener(&mut self, id: u64) -> Jr<GlobalRef> {
        let obj = self.env.new_object(
            "dev/svara/player/bridge/UiListener",
            "(J)V",
            &[JValue::Long(id as jlong)],
        )?;
        self.global(&obj)
    }

    pub fn res_id(&mut self, name: &str) -> i32 {
        if let Some(v) = self.res_cache.get(name) {
            return *v;
        }
        let mut rid = 0i32;
        let r = (|| -> Jr<i32> {
            let pkg: JString = self
                .env
                .call_method(self.ctx.as_obj(), "getPackageName", "()Ljava/lang/String;", &[])?
                .l()?
                .into();
            let nj: JString = self.env.new_string(name)?;
            let tj: JString = self.env.new_string("drawable")?;
            let pkg_obj: JObject = pkg.into();
            let nj_obj: JObject = nj.into();
            let t_obj: JObject = tj.into();
            let res = self
                .env
                .call_method(self.ctx.as_obj(), "getResources", "()Landroid/content/res/Resources;", &[])?
                .l()?;
            let id = self
                .env
                .call_method(
                    &res,
                    "getIdentifier",
                    "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)I",
                    &[
                        JValue::Object(&nj_obj),
                        JValue::Object(&t_obj),
                        JValue::Object(&pkg_obj),
                    ],
                )?
                .i()?;
            let _ = self.env.delete_local_ref(res);
            let _ = self.env.delete_local_ref(nj_obj);
            let _ = self.env.delete_local_ref(t_obj);
            let _ = self.env.delete_local_ref(pkg_obj);
            Ok(id)
        })();
        if let Ok(id) = r {
            rid = id;
        }
        self.res_cache.insert(name.to_string(), rid);
        rid
    }

    pub fn round_corners(&mut self, view: &GlobalRef, radius_dp: f32) {
        let px = self.dp(radius_dp) as jfloat;
        let _ = self.env.call_static_method(
            "dev/svara/player/bridge/AndroidTools",
            "roundCorners",
            "(Landroid/view/View;F)V",
            &[JValue::Object(view.as_obj()), JValue::Float(px)],
        );
    }

    pub fn rounded_bg(&mut self, color: i32, radius_dp: f32, stroke: Option<(i32, i32)>) -> Jr<JObject<'local>> {
        let bg = self.env.new_object("android/graphics/drawable/GradientDrawable", "()V", &[])?;
        self.env.call_method(&bg, "setColor", "(I)V", &[JValue::Int(color)])?;
        self.env.call_method(&bg, "setCornerRadius", "(F)V", &[JValue::Float(self.dp(radius_dp) as jfloat)])?;
        if let Some((w, col)) = stroke {
            self.env.call_method(&bg, "setStroke", "(II)V", &[JValue::Int(self.dp(w as f32)), JValue::Int(col)])?;
        }
        Ok(bg)
    }

    pub fn oval_ripple_bg(&mut self) -> Jr<JObject<'local>> {
        let bg = self.env.new_object("android/graphics/drawable/GradientDrawable", "()V", &[])?;
        self.env.call_method(&bg, "setShape", "(I)V", &[JValue::Int(1)])?; // OVAL
        self.env.call_method(&bg, "setColor", "(I)V", &[JValue::Int(palette::TRANSPARENT)])?;
        self.ripple_for(&bg)
    }

    pub fn ripple_for(&mut self, bg: &JObject<'local>) -> Jr<JObject<'local>> {
        let cs = self.env.call_static_method(
            "android/content/res/ColorStateList",
            "valueOf",
            "(I)Landroid/content/res/ColorStateList;",
            &[JValue::Int(c(0x40FFFFFF))],
        )?.l()?;
        let rd = self.env.new_object(
            "android/graphics/drawable/RippleDrawable",
            "(Landroid/content/res/ColorStateList;Landroid/graphics/drawable/Drawable;Landroid/graphics/drawable/Drawable;)V",
            &[JValue::Object(&cs), JValue::Object(bg), JValue::Object(&JObject::null())],
        )?;
        Ok(rd)
    }

    pub fn set_round_bg(&mut self, v: &GlobalRef, color: i32, radius_dp: f32, stroke: Option<(i32, i32)>, ripple: bool) {
        if let Ok(bg) = self.rounded_bg(color, radius_dp, stroke) {
            if ripple {
                if let Ok(rd) = self.ripple_for(&bg) {
                    let _ = self.env.call_method(v.as_obj(), "setBackground", "(Landroid/graphics/drawable/Drawable;)V", &[JValue::Object(&rd)]);
                    return;
                }
            }
            let _ = self.env.call_method(v.as_obj(), "setBackground", "(Landroid/graphics/drawable/Drawable;)V", &[JValue::Object(&bg)]);
        }
    }

    pub fn set_gradient_bg(&mut self, v: &GlobalRef, start: i32, end: i32, radius_dp: f32) {
        let r = (|| -> Jr<()> {
            let orient_name = self.env.new_string("TL_BR")?;
            let orient_obj: JObject = orient_name.into();
            let orient = self.env.call_static_method(
                "android/graphics/drawable/GradientDrawable$Orientation",
                "valueOf",
                "(Ljava/lang/String;)Landroid/graphics/drawable/GradientDrawable$Orientation;",
                &[JValue::Object(&orient_obj)],
            )?.l()?;
            let arr = self.env.new_int_array(2)?;
            self.env.set_int_array_region(&arr, 0, &[start, end])?;
            let arr_obj: JObject = arr.into();
            let gd = self.env.new_object(
                "android/graphics/drawable/GradientDrawable",
                "(Landroid/graphics/drawable/GradientDrawable$Orientation;[I)V",
                &[JValue::Object(&orient), JValue::Object(&arr_obj)],
            )?;
            self.env.call_method(&gd, "setCornerRadius", "(F)V", &[JValue::Float(self.dp(radius_dp) as jfloat)])?;
            self.env.call_method(v.as_obj(), "setBackground", "(Landroid/graphics/drawable/Drawable;)V", &[JValue::Object(&gd)])?;
            Ok(())
        })();
        if r.is_err() {
            self.set_round_bg(v, start, radius_dp, None, false);
        }
    }

    pub fn set_pad(&mut self, v: &GlobalRef, l: f32, t: f32, r: f32, b: f32) {
        let _ = self.env.call_method(
            v.as_obj(),
            "setPadding",
            "(IIII)V",
            &[JValue::Int(self.dp(l)), JValue::Int(self.dp(t)), JValue::Int(self.dp(r)), JValue::Int(self.dp(b))],
        );
    }

    pub fn linear(&mut self, vertical: bool, bg: Option<i32>) -> Jr<GlobalRef> {
        let obj = self.env.new_object("android/widget/LinearLayout", "(Landroid/content/Context;)V", &[JValue::Object(self.ctx.as_obj())])?;
        self.env.call_method(&obj, "setOrientation", "(I)V", &[JValue::Int(if vertical { 1 } else { 0 })])?;
        if let Some(col) = bg {
            self.env.call_method(&obj, "setBackgroundColor", "(I)V", &[JValue::Int(col)])?;
        }
        self.global(&obj)
    }

    pub fn frame(&mut self) -> Jr<GlobalRef> {
        let obj = self.env.new_object("android/widget/FrameLayout", "(Landroid/content/Context;)V", &[JValue::Object(self.ctx.as_obj())])?;
        self.global(&obj)
    }

    pub fn plain_view(&mut self, color: i32) -> Jr<GlobalRef> {
        let obj = self.env.new_object("android/view/View", "(Landroid/content/Context;)V", &[JValue::Object(self.ctx.as_obj())])?;
        self.env.call_method(&obj, "setBackgroundColor", "(I)V", &[JValue::Int(color)])?;
        self.global(&obj)
    }

    pub fn add_linear(&mut self, parent: &GlobalRef, child: &GlobalRef, w: Dim, h: Dim, margins: [f32; 4], weight: f32) {
        let d = self.density;
        let r = (|| -> Jr<()> {
            let lp = self.env.new_object(
                "android/widget/LinearLayout$LayoutParams",
                "(IIF)V",
                &[JValue::Int(w.px(d)), JValue::Int(h.px(d)), JValue::Float(weight)],
            )?;
            self.env.call_method(
                &lp,
                "setMargins",
                "(IIII)V",
                &[
                    JValue::Int((margins[0] * d).round() as i32),
                    JValue::Int((margins[1] * d).round() as i32),
                    JValue::Int((margins[2] * d).round() as i32),
                    JValue::Int((margins[3] * d).round() as i32),
                ],
            )?;
            self.env.call_method(
                parent.as_obj(),
                "addView",
                "(Landroid/view/View;Landroid/view/ViewGroup$LayoutParams;)V",
                &[JValue::Object(child.as_obj()), JValue::Object(&lp)],
            )?;
            Ok(())
        })();
        let _ = r;
    }

    pub fn add_frame(&mut self, parent: &GlobalRef, child: &GlobalRef, w: Dim, h: Dim, gravity: i32, margins: [f32; 4]) {
        let d = self.density;
        let r = (|| -> Jr<()> {
            let lp = self.env.new_object(
                "android/widget/FrameLayout$LayoutParams",
                "(II)V",
                &[JValue::Int(w.px(d)), JValue::Int(h.px(d))],
            )?;
            self.env.call_method(&lp, "setGravity", "(I)V", &[JValue::Int(gravity)])?;
            self.env.call_method(
                &lp,
                "setMargins",
                "(IIII)V",
                &[
                    JValue::Int((margins[0] * d).round() as i32),
                    JValue::Int((margins[1] * d).round() as i32),
                    JValue::Int((margins[2] * d).round() as i32),
                    JValue::Int((margins[3] * d).round() as i32),
                ],
            )?;
            self.env.call_method(
                parent.as_obj(),
                "addView",
                "(Landroid/view/View;Landroid/view/ViewGroup$LayoutParams;)V",
                &[JValue::Object(child.as_obj()), JValue::Object(&lp)],
            )?;
            Ok(())
        })();
        let _ = r;
    }

    pub fn set_gravity(&mut self, v: &GlobalRef, gravity: i32) {
        let _ = self.env.call_method(v.as_obj(), "setGravity", "(I)V", &[JValue::Int(gravity)]);
    }

    pub fn tv(&mut self, text: &str, sp: f32, color: i32, bold: bool) -> Jr<GlobalRef> {
        let obj = self.env.new_object("android/widget/TextView", "(Landroid/content/Context;)V", &[JValue::Object(self.ctx.as_obj())])?;
        let jt = self.jstr(text)?;
        self.env.call_method(&obj, "setText", "(Ljava/lang/CharSequence;)V", &[JValue::Object(&jt)])?;
        self.env.call_method(&obj, "setTextSize", "(IF)V", &[JValue::Int(2), JValue::Float(sp)])?;
        self.env.call_method(&obj, "setTextColor", "(I)V", &[JValue::Int(color)])?;
        if bold {
            if let Some(tf) = &self.bold_typeface {
                self.env.call_method(&obj, "setTypeface", "(Landroid/graphics/Typeface;I)V", &[JValue::Object(tf.as_obj()), JValue::Int(0)])?;
            } else {
                self.env.call_method(&obj, "setTypeface", "(Landroid/graphics/Typeface;I)V", &[JValue::Object(&JObject::null()), JValue::Int(1)])?;
            }
        }
        self.global(&obj)
    }

    pub fn tv_ellipsize(&mut self, text: &str, sp: f32, color: i32, bold: bool, max_lines: i32) -> Jr<GlobalRef> {
        let tv = self.tv(text, sp, color, bold)?;
        let _ = self.env.call_method(tv.as_obj(), "setMaxLines", "(I)V", &[JValue::Int(max_lines)]);
        if let Ok(end) = self.env.get_static_field("android/text/TextUtils$TruncateAt", "END", "Landroid/text/TextUtils$TruncateAt;").and_then(|v| v.l()) {
            let _ = self.env.call_method(tv.as_obj(), "setEllipsize", "(Landroid/text/TextUtils$TruncateAt;)V", &[JValue::Object(&end)]);
        }
        Ok(tv)
    }

    pub fn set_text(&mut self, tv: &GlobalRef, text: &str) {
        if let Ok(jt) = self.jstr(text) {
            let _ = self.env.call_method(tv.as_obj(), "setText", "(Ljava/lang/CharSequence;)V", &[JValue::Object(&jt)]);
        }
    }

    pub fn set_text_color(&mut self, tv: &GlobalRef, color: i32) {
        let _ = self.env.call_method(tv.as_obj(), "setTextColor", "(I)V", &[JValue::Int(color)]);
    }

    pub fn pill(&mut self, label: &str, bg: i32, fg: i32, radius_dp: f32, id: u64, bold: bool) -> Jr<GlobalRef> {
        let tv = self.tv(label, 13.0, fg, bold)?;
        self.env.call_method(tv.as_obj(), "setGravity", "(I)V", &[JValue::Int(17)])?; // CENTER
        self.env.call_method(tv.as_obj(), "setMinHeight", "(I)V", &[JValue::Int(self.dp(34.0))])?;
        self.set_pad(&tv, 14.0, 7.0, 14.0, 7.0);
        self.set_round_bg(&tv, bg, radius_dp, None, true);
        self.set_click(&tv, id);
        Ok(tv)
    }

    pub fn card(&mut self, pad_dp: f32, bg: i32, radius_dp: f32) -> Jr<GlobalRef> {
        let v = self.linear(true, Some(bg))?;
        self.set_round_bg(&v, bg, radius_dp, Some((1, palette::STROKE)), false);
        self.set_pad(&v, pad_dp, pad_dp, pad_dp, pad_dp);
        Ok(v)
    }

    pub fn icon(&mut self, name: &str, tint: i32) -> Jr<GlobalRef> {
        let obj = self.env.new_object("android/widget/ImageView", "(Landroid/content/Context;)V", &[JValue::Object(self.ctx.as_obj())])?;
        let rid = self.res_id(name);
        if rid != 0 {
            self.env.call_method(&obj, "setImageResource", "(I)V", &[JValue::Int(rid)])?;
        }
        self.env.call_method(&obj, "setColorFilter", "(I)V", &[JValue::Int(tint)])?;
        self.global(&obj)
    }

    pub fn icon_btn(&mut self, name: &str, tint: i32, size_dp: f32, id: u64) -> Jr<GlobalRef> {
        let iv = self.icon(name, tint)?;
        self.set_pad(&iv, 9.0, 9.0, 9.0, 9.0);
        if let Ok(bg) = self.oval_ripple_bg() {
            self.env.call_method(iv.as_obj(), "setBackground", "(Landroid/graphics/drawable/Drawable;)V", &[JValue::Object(&bg)])?;
        }
        self.set_click(&iv, id);
        let _ = size_dp;
        Ok(iv)
    }

    pub fn image_card(&mut self, radius_dp: f32, id: u64) -> Jr<GlobalRef> {
        let obj = self.env.new_object("android/widget/ImageView", "(Landroid/content/Context;)V", &[JValue::Object(self.ctx.as_obj())])?;
        let crop = self.jstr("CENTER_CROP")?;
        if let Ok(scale) = self.env.call_static_method(
            "android/widget/ImageView$ScaleType",
            "valueOf",
            "(Ljava/lang/String;)Landroid/widget/ImageView$ScaleType;",
            &[JValue::Object(&crop)],
        ).and_then(|v| v.l()) {
            let _ = self.env.call_method(&obj, "setScaleType", "(Landroid/widget/ImageView$ScaleType;)V", &[JValue::Object(&scale)]);
        }
        let g = self.global(&obj)?;
        self.set_round_bg(&g, palette::ELEVATED, radius_dp, None, false);
        self.round_corners(&g, radius_dp);
        if id != 0 {
            self.set_click(&g, id);
        }
        Ok(g)
    }

    pub fn set_bitmap(&mut self, iv: &GlobalRef, bytes: &[u8]) {
        let r = (|| -> Jr<()> {
            if bytes.is_empty() || bytes.len() > 12_000_000 { return Ok(()); }
            let ba = self.env.byte_array_from_slice(bytes)?;
            let ba_obj: JObject = JObject::from(ba);
            let bmp = self.env.call_static_method(
                "android/graphics/BitmapFactory",
                "decodeByteArray",
                "([BII)Landroid/graphics/Bitmap;",
                &[JValue::Object(&ba_obj), JValue::Int(0), JValue::Int(bytes.len() as jint)],
            )?.l()?;
            if bmp.as_raw() != std::ptr::null_mut() {
                self.env.call_method(iv.as_obj(), "setImageBitmap", "(Landroid/graphics/Bitmap;)V", &[JValue::Object(&bmp)])?;
            }
            Ok(())
        })();
        let _ = r;
    }

    pub fn set_tint(&mut self, iv: &GlobalRef, color: i32) {
        let _ = self.env.call_method(iv.as_obj(), "setColorFilter", "(I)V", &[JValue::Int(color)]);
    }

    pub fn set_image_res(&mut self, iv: &GlobalRef, name: &str) {
        let rid = self.res_id(name);
        if rid != 0 {
            let _ = self.env.call_method(iv.as_obj(), "setImageResource", "(I)V", &[JValue::Int(rid)]);
        }
    }

    pub fn set_click(&mut self, v: &GlobalRef, id: u64) {
        if let Ok(l) = self.listener(id) {
            let _ = self.env.call_method(v.as_obj(), "setOnClickListener", "(Landroid/view/View$OnClickListener;)V", &[JValue::Object(l.as_obj())]);
        }
        let _ = self.env.call_method(v.as_obj(), "setClickable", "(Z)V", &[JValue::Bool(1)]);
    }

    pub fn edit(&mut self, hint: &str, initial: &str, id: u64) -> Jr<GlobalRef> {
        let obj = self.env.new_object("android/widget/EditText", "(Landroid/content/Context;)V", &[JValue::Object(self.ctx.as_obj())])?;
        self.env.call_method(&obj, "setSingleLine", "(Z)V", &[JValue::Bool(1)])?;
        let jh = self.jstr(hint)?;
        self.env.call_method(&obj, "setHint", "(Ljava/lang/CharSequence;)V", &[JValue::Object(&jh)])?;
        self.env.call_method(&obj, "setHintTextColor", "(I)V", &[JValue::Int(palette::MUTED)])?;
        self.env.call_method(&obj, "setTextColor", "(I)V", &[JValue::Int(palette::TEXT)])?;
        self.env.call_method(&obj, "setTextSize", "(IF)V", &[JValue::Int(2), JValue::Float(14.0)])?;
        self.env.call_method(&obj, "setInputType", "(I)V", &[JValue::Int(1)])?;
        if !initial.is_empty() {
            let jt = self.jstr(initial)?;
            self.env.call_method(&obj, "setText", "(Ljava/lang/CharSequence;)V", &[JValue::Object(&jt)])?;
        }
        let g = self.global(&obj)?;
        self.set_pad(&g, 14.0, 11.0, 14.0, 11.0);
        self.set_round_bg(&g, palette::SURFACE, 14.0, Some((1, palette::STROKE)), false);
        if id != 0 {
            if let Ok(l) = self.listener(id) {
                self.env.call_method(g.as_obj(), "addTextChangedListener", "(Landroid/text/TextWatcher;)V", &[JValue::Object(l.as_obj())])?;
            }
        }
        Ok(g)
    }

    pub fn get_edit_text(&mut self, edit: &GlobalRef) -> String {
        let r = (|| -> Jr<String> {
            let cs = self.env.call_method(edit.as_obj(), "getText", "()Landroid/text/Editable;", &[])?.l()?;
            let s: JString = self.env.call_method(&cs, "toString", "()Ljava/lang/String;", &[])?.l()?.into();
            let str_obj = self.env.get_string(&s)?;
            Ok(str_obj.into())
        })();
        r.unwrap_or_default()
    }

    pub fn seek(&mut self, max: i32, progress: i32, id: u64) -> Jr<GlobalRef> {
        let obj = self.env.new_object("android/widget/SeekBar", "(Landroid/content/Context;)V", &[JValue::Object(self.ctx.as_obj())])?;
        self.env.call_method(&obj, "setMax", "(I)V", &[JValue::Int(max.max(1))])?;
        self.env.call_method(&obj, "setProgress", "(I)V", &[JValue::Int(progress.max(0))])?;
        if let Ok(cs) = self.env.call_static_method("android/content/res/ColorStateList", "valueOf", "(I)Landroid/content/res/ColorStateList;", &[JValue::Int(palette::ACCENT)]).and_then(|v| v.l()) {
            let _ = self.env.call_method(&obj, "setProgressTintList", "(Landroid/content/res/ColorStateList;)V", &[JValue::Object(&cs)]);
            let _ = self.env.call_method(&obj, "setThumbTintList", "(Landroid/content/res/ColorStateList;)V", &[JValue::Object(&cs)]);
        }
        let g = self.global(&obj)?;
        if let Ok(l) = self.listener(id) {
            let _ = self.env.call_method(g.as_obj(), "setOnSeekBarChangeListener", "(Landroid/widget/SeekBar$OnSeekBarChangeListener;)V", &[JValue::Object(l.as_obj())]);
        }
        Ok(g)
    }

    pub fn set_progress(&mut self, sb: &GlobalRef, progress: i32) {
        let _ = self.env.call_method(sb.as_obj(), "setProgress", "(I)V", &[JValue::Int(progress.max(0))]);
    }

    pub fn switch(&mut self, checked: bool, id: u64) -> Jr<GlobalRef> {
        let obj = self.env.new_object("android/widget/Switch", "(Landroid/content/Context;)V", &[JValue::Object(self.ctx.as_obj())])?;
        self.env.call_method(&obj, "setChecked", "(Z)V", &[JValue::Bool(if checked { 1 } else { 0 })])?;
        if let Ok(cs) = self.env.call_static_method("android/content/res/ColorStateList", "valueOf", "(I)Landroid/content/res/ColorStateList;", &[JValue::Int(palette::ACCENT)]).and_then(|v| v.l()) {
            let _ = self.env.call_method(&obj, "setThumbTintList", "(Landroid/content/res/ColorStateList;)V", &[JValue::Object(&cs)]);
        }
        let g = self.global(&obj)?;
        if let Ok(l) = self.listener(id) {
            let _ = self.env.call_method(g.as_obj(), "setOnCheckedChangeListener", "(Landroid/widget/CompoundButton$OnCheckedChangeListener;)V", &[JValue::Object(l.as_obj())]);
        }
        Ok(g)
    }

    pub fn scroll(&mut self, child: &GlobalRef) -> Jr<GlobalRef> {
        let obj = self.env.new_object("android/widget/ScrollView", "(Landroid/content/Context;)V", &[JValue::Object(self.ctx.as_obj())])?;
        self.env.call_method(&obj, "setOverScrollMode", "(I)V", &[JValue::Int(2)])?;
        self.env.call_method(&obj, "addView", "(Landroid/view/View;)V", &[JValue::Object(child.as_obj())])?;
        self.global(&obj)
    }

    pub fn hscroll(&mut self, child: &GlobalRef) -> Jr<GlobalRef> {
        let obj = self.env.new_object("android/widget/HorizontalScrollView", "(Landroid/content/Context;)V", &[JValue::Object(self.ctx.as_obj())])?;
        self.env.call_method(&obj, "setHorizontalScrollBarEnabled", "(Z)V", &[JValue::Bool(0)])?;
        self.env.call_method(&obj, "setOverScrollMode", "(I)V", &[JValue::Int(2)])?;
        self.env.call_method(&obj, "addView", "(Landroid/view/View;)V", &[JValue::Object(child.as_obj())])?;
        self.global(&obj)
    }

    pub fn clear(&mut self, parent: &GlobalRef) {
        let _ = self.env.call_method(parent.as_obj(), "removeAllViews", "()V", &[]);
    }

    pub fn set_visibility(&mut self, view: &GlobalRef, visible: bool) {
        let _ = self.env.call_method(view.as_obj(), "setVisibility", "(I)V", &[JValue::Int(if visible { 0 } else { 8 })]);
    }

    pub fn toast(&mut self, activity: &GlobalRef, msg: &str) {
        let r = (|| -> Jr<()> {
            let jm = self.jstr(msg)?;
            let toast = self.env.call_static_method(
                "android/widget/Toast",
                "makeText",
                "(Landroid/content/Context;Ljava/lang/CharSequence;I)Landroid/widget/Toast;",
                &[JValue::Object(activity.as_obj()), JValue::Object(&jm), JValue::Int(1)],
            )?.l()?;
            self.env.call_method(&toast, "show", "()V", &[])?;
            Ok(())
        })();
        let _ = r;
    }

    pub fn set_activity_home_mode(&mut self, activity: &GlobalRef, home: bool) {
        let _ = self.env.call_method(activity.as_obj(), "setHomeMode", "(Z)V", &[JValue::Bool(if home { 1 } else { 0 })]);
    }

    pub fn set_modal_visible(&mut self, activity: &GlobalRef, visible: bool) {
        let _ = self.env.call_method(activity.as_obj(), "setModalVisible", "(Z)V", &[JValue::Bool(if visible { 1 } else { 0 })]);
    }

    pub fn set_now_playing_visible(&mut self, activity: &GlobalRef, visible: bool) {
        let _ = self.env.call_method(activity.as_obj(), "setNowPlayingVisible", "(Z)V", &[JValue::Bool(if visible { 1 } else { 0 })]);
    }

    pub fn get_container(&mut self, activity: &GlobalRef, method: &str) -> Option<GlobalRef> {
        let obj = self.env.call_method(activity.as_obj(), method, "()Landroid/widget/FrameLayout;", &[]).ok()?.l().ok()?;
        if obj.as_raw().is_null() { return None; }
        self.env.new_global_ref(obj).ok()
    }

    pub fn get_linear_container(&mut self, activity: &GlobalRef, method: &str) -> Option<GlobalRef> {
        let obj = self.env.call_method(activity.as_obj(), method, "()Landroid/widget/LinearLayout;", &[]).ok()?.l().ok()?;
        if obj.as_raw().is_null() { return None; }
        self.env.new_global_ref(obj).ok()
    }

    pub fn get_webview(&mut self, activity: &GlobalRef) -> Option<GlobalRef> {
        let obj = self.env.call_method(activity.as_obj(), "getWebView", "()Landroid/webkit/WebView;", &[]).ok()?.l().ok()?;
        if obj.as_raw().is_null() { return None; }
        self.env.new_global_ref(obj).ok()
    }

    pub fn call_container_int(&mut self, container: &GlobalRef, method: &str) -> i32 {
        self.env.call_method(container.as_obj(), method, "()I", &[]).and_then(|v| v.i()).unwrap_or(0)
    }

    pub fn unused_class(_c: JClass) {}
}
