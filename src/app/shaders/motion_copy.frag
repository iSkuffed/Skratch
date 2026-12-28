// The cover, opaque. Row 0 of every target is the top of the picture.
uniform sampler2D u_tex;
uniform float u_side;
out vec4 o;
void main() {
    o = vec4(texture(u_tex, gl_FragCoord.xy / u_side).rgb, 1.0);
}
