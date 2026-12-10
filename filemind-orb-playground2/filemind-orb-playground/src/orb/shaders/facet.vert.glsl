attribute float aFace;
varying vec3 vN; varying vec3 vV; varying float vFace;
void main(){
  vFace = aFace; vN = normalMatrix * normal;
  vec4 mv = modelViewMatrix * vec4(position, 1.0);
  vV = -mv.xyz; gl_Position = projectionMatrix * mv;
}
