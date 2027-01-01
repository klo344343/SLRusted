using System;
using System.Globalization;
using System.IO;
using UnityEngine;
using UnityEditor.SceneManagement;

// Synthetic grounded CharacterController state only: no game actions or targets.
public static class Cct939ZeroMoveParity {
    const float Radius=.36f,Height=1.875f,Skin=.06f,Step=.22f,Slope=45f;
    static string N(float x)=>x.ToString("R",CultureInfo.InvariantCulture);
    static string B(bool x)=>x?"1":"0";
    static void Case(StreamWriter w,int hz,float min,float horizontal,bool zero,bool focusClamp) {
        var floor=new GameObject("synthetic floor");var body=new GameObject("controller");
        try {
            floor.transform.position=new Vector3(0,-.25f,0);floor.AddComponent<BoxCollider>().size=new Vector3(20,.5f,20);
            body.layer=8;body.transform.position=new Vector3(0,.9975f,0);
            var cc=body.AddComponent<CharacterController>();cc.radius=Radius;cc.height=Height;cc.skinWidth=Skin;cc.stepOffset=Step;cc.slopeLimit=Slope;cc.minMoveDistance=min;cc.center=Vector3.zero;
            Physics.SyncTransforms();float dt=1f/hz;
            for(int i=0;i<20;i++)cc.Move(Vector3.down*(10f*dt));
            if(!cc.isGrounded)throw new InvalidOperationException("failed initial grounding");
            Vector3 p0=body.transform.position;
            // FpcJumpController.ProcessJump returns yVelocity=0 for suppressed jump; normal
            // grounded movement instead uses -10 m/s. Both use the same controller Move.
            float y=zero?0f:-10f;
            var flags=cc.Move(new Vector3(horizontal,y,0)*dt);bool grounded=cc.isGrounded;Vector3 p1=body.transform.position;
            // FpcMotor's next frame either sticks again, or applies half-frame gravity.
            // Full focus while non-lunging has a stock downward clamp before that gravity.
            float vy=grounded?-10f:(focusClamp?-6.195652f:0f)-.5f*19.6f*dt;
            var nextFlags=cc.Move(new Vector3(horizontal,vy,0)*dt);bool next=cc.isGrounded;Vector3 p2=body.transform.position;
            w.WriteLine(String.Join(",",new[]{hz.ToString(CultureInfo.InvariantCulture),N(min),N(horizontal),B(zero),B(focusClamp),"1",B(grounded),((int)flags).ToString(),N(p1.x-p0.x),N(p1.y-p0.y),N(vy),B(next),((int)nextFlags).ToString(),N(p2.x-p1.x),N(p2.y-p1.y)}));
        } finally {UnityEngine.Object.DestroyImmediate(body);UnityEngine.Object.DestroyImmediate(floor);Physics.SyncTransforms();}
    }
    public static void RunBatch() {
        var args=Environment.GetCommandLineArgs();int i=Array.IndexOf(args,"-parityOutput");if(i<0||i+1>=args.Length)throw new InvalidOperationException("missing -parityOutput");
        string output=args[i+1];Directory.CreateDirectory(output);EditorSceneManager.NewScene(NewSceneSetup.EmptyScene,NewSceneMode.Single);
        var old=Physics.queriesHitBackfaces;Physics.queriesHitBackfaces=false;
        try {using(var w=new StreamWriter(Path.Combine(output,"cct939-zero-move-native.csv"))) {
            w.WriteLine("hz,min_move,horizontal_speed,zero_vertical,focus_clamp,initial_grounded,grounded_after,flags_after,dx_after,dy_after,next_vy,grounded_next,flags_next,dx_next,dy_next");
            foreach(int hz in new[]{60,190})foreach(float min in new[]{0f,.001f})foreach(float horizontal in new[]{0f,.05f,.598f})foreach(bool zero in new[]{false,true})foreach(bool focusClamp in new[]{false,true})Case(w,hz,min,horizontal,zero,focusClamp);
        }}finally{Physics.queriesHitBackfaces=old;EditorSceneManager.NewScene(NewSceneSetup.EmptyScene,NewSceneMode.Single);}
        File.WriteAllText(Path.Combine(output,"unity-status.txt"),"Cct939ZeroMoveParity PASS\nCOMPLETE\n");
    }
}
