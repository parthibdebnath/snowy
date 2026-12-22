//! GLSL programs. All geometry is in physical pixels with a top-left origin.

pub const FULLSCREEN_VS: &str = r#"#version 330 core
out vec2 vUv;
void main() {
    vec2 c = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
    vUv = c;
    gl_Position = vec4(c * 2.0 - 1.0, 0.0, 1.0);
}
"#;

/// First pass only: captured X11 pixels are BGRX, so swizzle and force opaque.
pub const COPY_BGRA_FS: &str = r#"#version 330 core
in vec2 vUv;
out vec4 o;
uniform sampler2D uTex;
void main() { o = vec4(texture(uTex, vUv).bgr, 1.0); }
"#;

/// Dual-filter (Kawase) downsample.
pub const BLUR_DOWN_FS: &str = r#"#version 330 core
in vec2 vUv;
out vec4 o;
uniform sampler2D uTex;
uniform vec2 uHalf;
uniform float uOffset;
void main() {
    vec2 h = uHalf * uOffset;
    vec4 s = texture(uTex, vUv) * 4.0;
    s += texture(uTex, vUv - h);
    s += texture(uTex, vUv + h);
    s += texture(uTex, vUv + vec2(h.x, -h.y));
    s += texture(uTex, vUv - vec2(h.x, -h.y));
    o = s / 8.0;
}
"#;

/// Dual-filter (Kawase) upsample.
pub const BLUR_UP_FS: &str = r#"#version 330 core
in vec2 vUv;
out vec4 o;
uniform sampler2D uTex;
uniform vec2 uHalf;
uniform float uOffset;
void main() {
    vec2 h = uHalf * uOffset;
    vec4 s = texture(uTex, vUv + vec2(-h.x * 2.0, 0.0));
    s += texture(uTex, vUv + vec2(-h.x, h.y)) * 2.0;
    s += texture(uTex, vUv + vec2(0.0, h.y * 2.0));
    s += texture(uTex, vUv + vec2(h.x, h.y)) * 2.0;
    s += texture(uTex, vUv + vec2(h.x * 2.0, 0.0));
    s += texture(uTex, vUv + vec2(h.x, -h.y)) * 2.0;
    s += texture(uTex, vUv + vec2(0.0, -h.y * 2.0));
    s += texture(uTex, vUv + vec2(-h.x, -h.y)) * 2.0;
    o = s / 12.0;
}
"#;

/// The Liquid Glass material.
///
/// Every glass surface on screen is one signed distance field, so the search
/// field and the filter circles merge like droplets as they separate. The
/// material refracts the frosted backdrop through a rounded bezel, splits the
/// channels slightly at the rim, boosts saturation, and adds a directional
/// specular edge. Pixels inside the shape are opaque because they already
/// contain the backdrop, which leaves the desktop visible only around it.
pub const GLASS_FS: &str = r#"#version 330 core
in vec2 vUv;
out vec4 o;

uniform vec2 uRes;
uniform sampler2D uBlur;
uniform vec4 uBackdrop;      // window origin in backdrop px (xy), backdrop size (zw)
uniform int uCount;
uniform vec4 uShapes[5];     // cx, cy, half-w, half-h
uniform float uRadii[5];
uniform float uK;            // droplet merge distance
uniform float uScale;        // device pixel ratio
uniform float uOpacity;
uniform float uDark;
uniform vec3 uXform;         // scale, cx, cy

float sdRR(vec2 p, vec2 b, float r) {
    vec2 q = abs(p) - b + r;
    return min(max(q.x, q.y), 0.0) + length(max(q, 0.0)) - r;
}

float smin(float a, float b, float k) {
    float h = max(k - abs(a - b), 0.0) / max(k, 1e-3);
    return min(a, b) - h * h * k * 0.25;
}

float field(vec2 p) {
    float d = 1e6;
    for (int i = 0; i < uCount; i++) {
        vec4 s = uShapes[i];
        if (s.z <= 0.01) continue;
        d = smin(d, sdRR(p - s.xy, s.zw, min(uRadii[i], min(s.z, s.w))), uK);
    }
    return d;
}

float hash(vec2 p) {
    return fract(sin(dot(p, vec2(12.9898, 78.233))) * 43758.5453);
}

vec3 sampleGlass(vec2 p) {
    return texture(uBlur, (uBackdrop.xy + p) / uBackdrop.zw).rgb;
}

void main() {
    vec2 p = vec2(vUv.x, 1.0 - vUv.y) * uRes;
    p = (p - uXform.yz) / uXform.x + uXform.yz;

    float d = field(p);

    // Soft ambient shadow outside the glass.
    float sd = field(p - vec2(0.0, 12.0 * uScale));
    float sr = 44.0 * uScale;
    float sa = clamp(1.0 - max(sd, 0.0) / sr, 0.0, 1.0);
    float shadow = sa * sa * sa * mix(0.028, 0.16, uDark);
    float ctact = clamp(1.0 - max(d, 0.0) / (3.0 * uScale), 0.0, 1.0);
    shadow = max(shadow, ctact * mix(0.02, 0.08, uDark));

    float cov = clamp(0.5 - d, 0.0, 1.0);
    if (cov <= 0.0) {
        o = vec4(0.0, 0.0, 0.0, shadow * uOpacity);
        return;
    }

    // Surface normal from the distance field.
    float e = 1.0;
    vec2 g = vec2(field(p + vec2(e, 0.0)) - field(p - vec2(e, 0.0)),
                  field(p + vec2(0.0, e)) - field(p - vec2(0.0, e)));
    float gl = length(g);
    g = gl > 1e-4 ? g / gl : vec2(0.0);

    // Bezel profile: 0 in the flat centre, 1 at the very edge.
    float bezel = 16.0 * uScale;
    float t = clamp(-d / bezel, 0.0, 1.0);
    float lens = pow(1.0 - t, 2.6);

    // Refraction bends the backdrop inward at the rim, with slight dispersion.
    float bend = lens * 24.0 * uScale;
    vec3 col;
    col.r = sampleGlass(p - g * bend * 1.07).r;
    col.g = sampleGlass(p - g * bend).g;
    col.b = sampleGlass(p - g * bend * 0.93).b;

    // Vibrancy.
    float luma = dot(col, vec3(0.2126, 0.7152, 0.0722));
    col = mix(vec3(luma), col, mix(1.28, 1.6, uDark));

    if (uDark > 0.5) {
        // Dark glass darkens the saturated backdrop rather than veiling it in grey, so
        // it keeps the hue of whatever is behind it. Near black gets a small lift, to
        // stay visible as a surface.
        float floorLift = pow(1.0 - clamp(luma, 0.0, 1.0), 4.0) * 0.075;
        col = col * 0.43 + 0.015 + floorLift;
    } else {
        // Light glass: bright milky veil with a touch of backdrop colour.
        col = mix(col, vec3(0.925, 0.945, 0.995), 0.56);
        col *= 1.012;
    }

    // Inner glow where the bezel catches light.
    float glow = pow(1.0 - clamp(-d / (10.0 * uScale), 0.0, 1.0), 3.0);
    col += glow * mix(0.05, 0.02, uDark);

    // Directional specular on the rim, strongest up-left and down-right.
    vec2 light = normalize(vec2(-0.45, -0.89));
    float ndl = dot(g, light);
    float rimW = 1.35 * uScale;
    float rim = smoothstep(rimW, 0.0, -d);
    float spec = pow(abs(ndl), 2.2);
    float rimA = rim * spec * mix(0.55, 0.36, uDark);
    col = mix(col, vec3(1.0), rimA);

    // Hairline that defines the silhouette.
    float line = smoothstep(1.0 * uScale, 0.0, -d);
    vec3 lineCol = uDark > 0.5 ? vec3(1.0) : vec3(0.40, 0.42, 0.50);
    col = mix(col, lineCol, line * mix(0.42, 0.12, uDark) * (1.0 - rimA));

    // Dither away banding in the slow gradients.
    col += (hash(p) - 0.5) / 255.0;

    vec4 glass = vec4(clamp(col, 0.0, 1.0), 1.0);
    vec4 outside = vec4(0.0, 0.0, 0.0, shadow);
    o = mix(outside, glass, cov) * uOpacity;
}
"#;

pub const QUAD_VS: &str = r#"#version 330 core
layout(location = 0) in vec4 aRect;
layout(location = 1) in vec4 aUv;
layout(location = 2) in vec4 aColor;
layout(location = 3) in vec4 aParams;
layout(location = 4) in vec4 aBorder;
uniform vec2 uRes;
uniform vec3 uXform;
out vec2 vLocal;
out vec2 vHalf;
out vec2 vTex;
out vec4 vColor;
out vec4 vParams;
out vec4 vBorder;
out vec2 vPos;
void main() {
    vec2 c = vec2(float(gl_VertexID & 1), float((gl_VertexID >> 1) & 1));
    vec2 p = aRect.xy + c * aRect.zw;
    vPos = p;
    vHalf = aRect.zw * 0.5;
    vLocal = (c - 0.5) * aRect.zw;
    vTex = aUv.xy + c * aUv.zw;
    vColor = aColor;
    vParams = aParams;
    vBorder = aBorder;
    p = (p - uXform.yz) * uXform.x + uXform.yz;
    vec2 ndc = p / uRes * 2.0 - 1.0;
    gl_Position = vec4(ndc.x, -ndc.y, 0.0, 1.0);
}
"#;

pub const QUAD_FS: &str = r#"#version 330 core
in vec2 vLocal;
in vec2 vHalf;
in vec2 vTex;
in vec4 vColor;
in vec4 vParams;   // radius, border width, kind, gamma
in vec4 vBorder;
in vec2 vPos;
out vec4 o;
uniform sampler2D uAlpha;
uniform sampler2D uColor;
uniform sampler2D uImage;
uniform vec4 uClip;      // cx, cy, half-w, half-h
uniform float uClipR;
uniform float uOpacity;

float sdRR(vec2 p, vec2 b, float r) {
    vec2 q = abs(p) - b + r;
    return min(max(q.x, q.y), 0.0) + length(max(q, 0.0)) - r;
}

void main() {
    float kind = vParams.z;
    vec4 c;
    if (kind < 0.5) {
        float d = sdRR(vLocal, vHalf, min(vParams.x, min(vHalf.x, vHalf.y)));
        float a = clamp(0.5 - d, 0.0, 1.0);
        c = vColor * a;
        if (vParams.y > 0.0) {
            float inner = clamp(0.5 - (d + vParams.y), 0.0, 1.0);
            c = mix(vBorder * a, vColor * a, inner);
        }
    } else if (kind < 1.5) {
        float a = texture(uAlpha, vTex).r;
        c = vColor * pow(a, vParams.w);
    } else if (kind < 2.5) {
        c = texture(uColor, vTex) * vColor;
        if (vParams.x > 0.0) {
            float d = sdRR(vLocal, vHalf, min(vParams.x, min(vHalf.x, vHalf.y)));
            c *= clamp(0.5 - d, 0.0, 1.0);
        }
    } else if (kind < 3.5) {
        c = texture(uImage, vTex) * vColor;
        if (vParams.x > 0.0) {
            float d = sdRR(vLocal, vHalf, min(vParams.x, min(vHalf.x, vHalf.y)));
            c *= clamp(0.5 - d, 0.0, 1.0);
        }
    } else if (kind < 4.5) {
        // Vertical gradient from the fill colour down to the second colour.
        float d = sdRR(vLocal, vHalf, min(vParams.x, min(vHalf.x, vHalf.y)));
        float t = clamp(vLocal.y / (vHalf.y * 2.0) + 0.5, 0.0, 1.0);
        c = mix(vColor, vBorder, t) * clamp(0.5 - d, 0.0, 1.0);
    } else if (kind > 6.5) {
        // A cross.
        vec2 p = abs(vec2(vLocal.x + vLocal.y, vLocal.x - vLocal.y)) * 0.7071;
        vec2 q = vec2(min(p.x, p.y), max(p.x, p.y));
        c = vColor * clamp(0.5 - (length(vec2(q.x, max(q.y - vHalf.x * 0.55, 0.0))) - vHalf.x * 0.085), 0.0, 1.0);
    } else if (kind > 5.5) {
        // A microphone.
        vec2 p = vLocal / vHalf.x;
        float d = length(p - vec2(0.0, clamp(p.y, -0.52, -0.08))) - 0.25;
        vec2 q = p - vec2(0.0, -0.08);
        float cup = q.y > 0.0 ? abs(length(q) - 0.46) : length(vec2(abs(q.x) - 0.46, q.y));
        d = min(d, cup - 0.055);
        d = min(d, length(p - vec2(0.0, clamp(p.y, 0.40, 0.70))) - 0.055);
        d = min(d, length(p - vec2(clamp(p.x, -0.22, 0.22), 0.72)) - 0.055);
        c = vColor * clamp(0.5 - d * vHalf.x, 0.0, 1.0);
    } else {
        // A snowflake. vParams.x is the arm that is lit, or below zero for all of them.
        float r = vHalf.x;
        vec2 p = vLocal;
        float turn = atan(p.x, -p.y) / 6.2831853 * 6.0;
        float arm = floor(turn + 0.5);
        float a = arm * 6.2831853 / 6.0;
        vec2 q = vec2(cos(a) * p.x + sin(a) * p.y, sin(a) * p.x - cos(a) * p.y);
        q.x = abs(q.x);
        float w = r * 0.075;
        float d = length(q - vec2(0.0, clamp(q.y, 0.0, r * 0.90))) - w;
        vec2 dir = vec2(0.7071);
        vec2 b = q - vec2(0.0, r * 0.50);
        d = min(d, length(b - dir * clamp(dot(b, dir), 0.0, r * 0.36)) - w);
        float lit = 1.0;
        if (vParams.x >= 0.0) lit = mix(1.0, 0.28, mod(vParams.x - arm, 6.0) / 5.0);
        c = vColor * clamp(0.5 - d, 0.0, 1.0) * lit;
    }
    float clip = clamp(0.5 - sdRR(vPos - uClip.xy, uClip.zw, uClipR), 0.0, 1.0);
    o = c * clip * uOpacity;
}
"#;
