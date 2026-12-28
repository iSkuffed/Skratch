// Drifting clouds from a tiling noise texture (256 lattice cells a side). Every offset arrives
// already wrapped to one tile, so nothing jumps however long the song plays.
uniform sampler2D u_noise;
uniform sampler2D u_mask;
uniform float u_side;
uniform float u_freq;    // lattice cells across the cover, first octave
uniform vec2 u_off[11];  // drift of each octave, in tiles: 5 of the cloud, 3 and 3 of its warp
uniform float u_turb;
uniform vec2 u_cover;    // the two ends of the cloud's edge
uniform vec4 u_color;    // rgb, opacity
out vec4 o;

// smooth value noise, one fetch
float noise(vec2 tile) {
    vec2 p = tile * 256.0;
    vec2 i = floor(p);
    vec2 f = fract(p);
    f = f * f * (3.0 - 2.0 * f);
    return textureLod(u_noise, (i + f + 0.5) / 256.0, 0.0).r;
}

float fbm(vec2 p, int first, int octaves) {
    float sum = 0.0, amp = 0.5, total = 0.0, scale = 1.0;
    // turned a little each octave, so the lattice never shows
    mat2 turn = mat2(0.8, 0.6, -0.6, 0.8);
    mat2 r = mat2(1.0);
    for (int i = 0; i < octaves; i++) {
        sum += amp * noise(r * p * scale + u_off[first + i] + float(first + i) * 0.137);
        total += amp;
        amp *= 0.55;
        scale *= 2.0;
        r = turn * r;
    }
    return sum / total;
}

float ign(vec2 p) {
    return fract(52.9829189 * fract(dot(p, vec2(0.06711056, 0.00583715))));
}

void main() {
    vec2 uv = gl_FragCoord.xy / u_side;
    float mask = texture(u_mask, uv).r;
    if (mask <= 0.0) discard;
    // wider than tall, as fog and smoke lie
    vec2 p = uv * vec2(1.0, 1.7) * u_freq / 256.0;
    vec2 warp = vec2(fbm(p, 5, 3), fbm(p, 8, 3)) - 0.5;
    float f = fbm(p + warp * (0.4 + 1.4 * u_turb) / 256.0, 0, 5);
    float a = smoothstep(u_cover.x, u_cover.y, f) * u_color.a * mask;
    float n = (ign(gl_FragCoord.xy) - 0.5) * step(0.0005, a) / 255.0;
    o = vec4(u_color.rgb * a + n, a);
}
