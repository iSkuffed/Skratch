// A soft round spot, or a streak, cut by the mask.
uniform sampler2D u_mask;
uniform float u_side;
uniform int u_kind;
in vec2 v_q;
in vec4 v_color;
in vec3 v_shape;
out vec4 o;
void main() {
    float half_len = v_shape.x;
    float a;
    float hot = 0.0; // an ember's white-yellow heart
    if (u_kind == 1) {
        // a streak: soft across, faint at the tail and brightest just behind the head
        float across = max(0.0, 1.0 - v_q.x * v_q.x);
        float t = clamp(v_q.y / (half_len + 1.0) * 0.5 + 0.5, 0.0, 1.0);
        a = across * t * sqrt(t) * (1.0 - smoothstep(0.85, 1.0, t));
        a *= 1.45;
    } else {
        float d = length(vec2(v_q.x, max(0.0, abs(v_q.y) - half_len)));
        a = 1.0 - smoothstep(1.0 - v_shape.y, 1.0, d);
        if (v_shape.z > 0.0) {
            // a soft core with a halo that is gone at the quad's edge
            a = 1.0 - smoothstep(0.1, 1.35, d);
            a = min(1.0, a + 0.8 * exp(-0.65 * d) * max(0.0, 1.0 - d / 4.0));
            hot = max(0.0, 1.0 - d);
        }
    }
    float mask = texture(u_mask, gl_FragCoord.xy / u_side).r;
    o = v_color * (a * mask);
    o.rgb += vec3(0.45, 0.35, 0.15) * (hot * v_color.a * mask);
}
