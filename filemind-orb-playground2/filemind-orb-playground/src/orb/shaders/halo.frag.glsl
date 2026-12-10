// Soft atmospheric scatter shell (additive). Brightest through the middle, no hard edge.
uniform vec3 uColor; uniform float uAlpha, uPow;
varying vec3 vP; varying vec3 vN; varying vec3 vV;
void main(){
  float f = pow(clamp(abs(dot(normalize(vN), normalize(vV))), 0., 1.), uPow);
  gl_FragColor = vec4(uColor * f * uAlpha, 1.);
}
