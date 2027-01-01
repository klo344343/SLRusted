using System;
using System.IO;
using System.Globalization;
using System.Collections.Generic;
using UnityEngine;
using UnityEditor.SceneManagement;

// Synthetic high-speed character movement only. No game agents, targets, attacks, or assets.
public static class Cct939SupportParity {
    const float Radius=.36f,Height=1.875f,Skin=.06f,Step=.22f,Slope=45f,Dt=1f/60f;
    static string N(float x) => x.ToString("R",CultureInfo.InvariantCulture);
    static string V(Vector3 p) => N(p.x)+","+N(p.y)+","+N(p.z);
    static readonly AnimationCurve JumpCurve=new AnimationCurve(new Keyframe(-13,4.5f,.1304347813129425f,.1304347813129425f),new Keyframe(10,7.5f,.1304347813129425f,.1304347813129425f));
    static readonly AnimationCurve SpeedCurve=new AnimationCurve(new Keyframe(-13,15,-.1277356892824173f,-.1277356892824173f),new Keyframe(10,12,-.1330687701702118f,-.1330687701702118f));
    static void Case(StreamWriter w,string name,string shape,Vector3 direction,Vector3 start,float wallYaw,float pitch) {
        var objects=new List<GameObject>(); Mesh mesh=null;
        Vector3 normal=Quaternion.Euler(0,wallYaw,0)*Vector3.right;
        Vector3 tangent=Quaternion.Euler(0,wallYaw,0)*Vector3.forward;
        Vector3 point(float x,float y,float z)=>normal*x+Vector3.up*y+tangent*z;
        void Box(Vector3 p,Vector3 size,Quaternion rotation) {var g=new GameObject("synthetic solid");objects.Add(g);g.transform.SetPositionAndRotation(p,rotation);g.AddComponent<BoxCollider>().size=size;}
        try {
            Box(new Vector3(0,-.25f,0),new Vector3(48,.5f,48),Quaternion.identity);
            if(shape=="wall_step" || shape=="wall_ramp") Box(point(1.6f,2,0),new Vector3(.2f,4f,30f),Quaternion.Euler(0,wallYaw,0));
            if(shape=="mesh") {
                var vertices=new List<Vector3>();var triangles=new List<int>();
                for(int i=-15;i<15;i++) {int j=vertices.Count;vertices.Add(point(1.5f,0,i));vertices.Add(point(1.5f,0,i+1));vertices.Add(point(1.5f,4,i+1));vertices.Add(point(1.5f,4,i));triangles.AddRange(new[]{j,j+1,j+2,j,j+2,j+3});}
                mesh=new Mesh();mesh.SetVertices(vertices);mesh.SetTriangles(triangles,0);mesh.RecalculateBounds();var g=new GameObject("synthetic mesh");objects.Add(g);g.AddComponent<MeshCollider>().sharedMesh=mesh;
            }
            // Physical support encountered while airborne beside the wall. Both shapes start
            // on the ordinary flat floor, and are long enough for every natural landing.
            if(shape=="wall_step") Box(point(0,.09f,8.4f),new Vector3(12,.18f,16),Quaternion.Euler(0,wallYaw,0));
            if(shape=="wall_ramp") {
                const float length=12f,thickness=.2f,angle=8f;
                float a=angle*Mathf.Deg2Rad;
                var rotation=Quaternion.Euler(0,wallYaw,0)*Quaternion.Euler(-angle,0,0);
                var topCenter=point(0,Mathf.Sin(a)*length*.5f,.4f+Mathf.Cos(a)*length*.5f);
                Box(topCenter-(rotation*Vector3.up)*(thickness*.5f),new Vector3(12,thickness,length),rotation);
            }
            var body=new GameObject("controller");objects.Add(body);body.layer=8;
            body.transform.position=point(start.x,start.y,start.z);
            var cc=body.AddComponent<CharacterController>();cc.radius=Radius;cc.height=Height;cc.skinWidth=Skin;cc.stepOffset=Step;cc.slopeLimit=Slope;cc.minMoveDistance=.001f;cc.center=Vector3.zero;
            Physics.SyncTransforms();bool grounded=false;float vy=0;float jump=JumpCurve.Evaluate(pitch), speed=SpeedCurve.Evaluate(pitch);
            for(int i=0;i<100;i++) {
                Vector3 before=body.transform.position;
                bool launch=i==20;
                if(launch && !grounded)throw new InvalidOperationException("failed initial grounding "+name);
                bool flight=i>20&&!grounded;
                Vector3 horizontal=flight?(normal*direction.x+tangent*direction.z).normalized*speed:Vector3.zero;
                if(horizontal.sqrMagnitude>0 && Physics.SphereCast(before,Radius,Vector3.down,out var h,Height/2,1,QueryTriggerInteraction.Ignore)) {
                    var n=Vector3.ProjectOnPlane(horizontal,h.normal).normalized*horizontal.magnitude;
                    horizontal=new Vector3(n.x,0,n.z);
                }
                if(launch) {grounded=false;vy=jump;}
                bool beforeGrounded=grounded;
                if(beforeGrounded)vy=-10;else vy-=.5f*19.6f*Dt;
                var move=(horizontal+Vector3.up*vy)*Dt;
                var flags=cc.Move(move); grounded=cc.isGrounded;
                if(beforeGrounded||grounded)vy=0;else vy-=.5f*19.6f*Dt;
                w.WriteLine(name+","+shape+","+N(wallYaw)+","+N(pitch)+","+N(jump)+","+N(speed)+","+i+","+V(before)+","+V(move)+","+V(body.transform.position)+","+(grounded?1:0)+","+(int)flags);
            }
        } finally {foreach(var g in objects)UnityEngine.Object.DestroyImmediate(g);if(mesh!=null)UnityEngine.Object.DestroyImmediate(mesh);Physics.SyncTransforms();}
    }
    // Dedicated batch entry point: only the six elevated-support CCT cases, no other parity runners.
    public static void RunBatch() {
        var args=Environment.GetCommandLineArgs();int i=Array.IndexOf(args,"-parityOutput");
        if(i<0||i+1>=args.Length)throw new InvalidOperationException("missing -parityOutput");
        Run(args[i+1]);File.WriteAllText(Path.Combine(args[i+1],"unity-status.txt"),"Cct939SupportParity PASS\nCOMPLETE\n");
    }
    public static void Run(string outputDirectory) {
        EditorSceneManager.NewScene(NewSceneSetup.EmptyScene,NewSceneMode.Single);
        var old=Physics.queriesHitBackfaces;Physics.queriesHitBackfaces=false;
        try {using(var w=new StreamWriter(Path.Combine(outputDirectory,"cct939-support-native.csv"))) {
            w.WriteLine("case,shape,yaw,pitch,jump,speed,tick,bx,by,bz,dx,dy,dz,x,y,z,grounded,flags");
            foreach(float pitch in new[]{0f,-13f,10f}) {
                string key=pitch.ToString(CultureInfo.InvariantCulture);
                Case(w,"step_"+key,"wall_step",new Vector3(.35f,0,1),new Vector3(.8f,.9975f,-3),0,pitch);
                Case(w,"ramp_"+key,"wall_ramp",new Vector3(.35f,0,1),new Vector3(.8f,.9975f,-3),33,pitch);
            }
        }}finally{Physics.queriesHitBackfaces=old;EditorSceneManager.NewScene(NewSceneSetup.EmptyScene,NewSceneMode.Single);}
    }
}
