// One direction of a gaussian blur. Wide blurs read a smaller mip so no pixel is skipped.
uniform sampler2D u_tex;
uniform float u_side;
uniform vec2 u_axis;    // (1,0) or (0,1)
uniform float u_sigma;  // texels of the target
uniform float u_weight; // share of the result this pass gives
out vec4 o;
void main() {
    vec2 uv = gl_FragCoord.xy / u_side;
    float spacing = max(1.0, u_sigma / 4.0);
    float lod = log2(spacing);
    vec3 sum = vec3(0.0);
    float total = 0.0;
    for (int i = -12; i <= 12; i++) {
        float x = float(i) * spacing;
        float w = exp(-0.5 * x * x / (u_sigma * u_sigma));
        sum += textureLod(u_tex, uv + u_axis * x / u_side, lod).rgb * w;
        total += w;
    }
    o = vec4(sum / total * u_weight, 1.0);
}
