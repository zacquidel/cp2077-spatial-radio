// CP2077 Spatial Radio — Flatscreen & VR Compatible Redscript Bridge
//
// Drives the native Rust 3D spatial radio engine (`cp2077_spatial_radio.dll`)
// using standard Cyberpunk 2077 camera, vehicle, and Static world raycast APIs
// so it works identically on both Flatscreen and CyberpunkVRPort builds.

public native func SpatialRadioIsEnabled() -> Bool
public native func SpatialRadioSelectStation(stationId: String) -> Bool
public native func SpatialRadioStop() -> Void
public native func SpatialRadioCommand(cmd: String) -> Bool
public native func SpatialRadioStatusJson() -> String
public native func SpatialRadioNowPlaying() -> String
public native func SpatialRadioUpdateSpatial(
  mode: Int32,
  listenerPos: Vector4,
  listenerFwd: Vector4,
  listenerRight: Vector4,
  emitterPos: Vector4,
  emitterFwd: Vector4,
  emitterRight: Vector4,
  doorOpenMask: Int32,
  brokenGlassMask: Int32,
  occlusion: Float,
  ducked: Bool,
  paused: Bool,
  radioVol: Float
) -> Void
public native func SpatialRadioBrokenGlassMask(
  vehicle: ref<Entity>,
  carPos: Vector4,
  carFwd: Vector4,
  carRight: Vector4
) -> Int32
public native func SpatialRadioIsCar(vehicle: ref<Entity>) -> Bool

public class SpatialRadioTickCallback extends DelayCallback {
  public let system: wref<SpatialRadioSystem>;

  public func Call() -> Void {
    if IsDefined(this.system) {
      this.system.OnSpatialTick();
    }
  }
}

public class SpatialRadioSystem extends ScriptableSystem {
  private let m_active: Bool;
  private let m_radioportMode: Bool;
  private let m_wasMounted: Bool;
  private let m_exitGraceTicks: Int32;
  private let m_occTickCount: Int32;
  private let m_cachedOcclusion: Float;
  private let m_lastVehicle: wref<VehicleObject>;
  private let m_tickScheduled: Bool;

  public final func SelectStation(stationId: String) -> Bool {
    if !SpatialRadioIsEnabled() {
      return false;
    }
    let player: ref<PlayerPuppet> = GetPlayer(this.GetGameInstance());
    let mounted: Bool = IsDefined(player) && IsDefined(player.GetMountedVehicle());
    this.m_radioportMode = !mounted;
    this.m_active = SpatialRadioSelectStation(stationId);
    if this.m_active {
      this.ScheduleTick();
    }
    return this.m_active;
  }

  public final func StopStation() -> Void {
    this.m_active = false;
    this.m_cachedOcclusion = 0.0;
    SpatialRadioStop();
  }

  public final func SetRadioportMode(on: Bool) -> Void {
    this.m_radioportMode = on;
  }

  public final func IsRadioportMode() -> Bool {
    return this.m_radioportMode;
  }

  public final func IsActive() -> Bool {
    return this.m_active;
  }

  private func ScheduleTick() -> Void {
    if this.m_tickScheduled || !this.m_active {
      return;
    }
    let cb = new SpatialRadioTickCallback();
    cb.system = this;
    GameInstance.GetDelaySystem(this.GetGameInstance()).DelayCallback(cb, 0.033, false);
    this.m_tickScheduled = true;
  }

  private func DoorOpenMask(veh: ref<VehicleObject>) -> Int32 {
    if !SpatialRadioIsCar(veh) {
      return 15; // Motorcycles are open-air (SIDE_ALL)
    }
    let ps: ref<VehicleComponentPS> = veh.GetVehiclePS();
    if !IsDefined(ps) {
      return 0;
    }
    let mask: Int32 = 0;
    let d0: VehicleDoorState = ps.GetDoorState(EVehicleDoor.seat_front_left);
    let d1: VehicleDoorState = ps.GetDoorState(EVehicleDoor.seat_front_right);
    let d2: VehicleDoorState = ps.GetDoorState(EVehicleDoor.seat_back_left);
    let d3: VehicleDoorState = ps.GetDoorState(EVehicleDoor.seat_back_right);
    if Equals(d0, VehicleDoorState.Open) || Equals(d0, VehicleDoorState.Detached)
      || Equals(d2, VehicleDoorState.Open) || Equals(d2, VehicleDoorState.Detached) {
      mask = mask | 1; // SIDE_LEFT
    }
    if Equals(d1, VehicleDoorState.Open) || Equals(d1, VehicleDoorState.Detached)
      || Equals(d3, VehicleDoorState.Open) || Equals(d3, VehicleDoorState.Detached) {
      mask = mask | 2; // SIDE_RIGHT
    }
    return mask;
  }

  private func WindowMask(veh: ref<VehicleObject>, carPos: Vector4, carFwd: Vector4, carRight: Vector4) -> Int32 {
    let mask: Int32 = SpatialRadioBrokenGlassMask(veh, carPos, carFwd, carRight);
    let ps: ref<VehicleComponentPS> = veh.GetVehiclePS();
    if !IsDefined(ps) {
      return mask;
    }
    if Equals(ps.GetWindowState(EVehicleDoor.seat_front_left), EVehicleWindowState.Open)
      || Equals(ps.GetWindowState(EVehicleDoor.seat_back_left), EVehicleWindowState.Open) {
      mask = mask | 1;
    }
    if Equals(ps.GetWindowState(EVehicleDoor.seat_front_right), EVehicleWindowState.Open)
      || Equals(ps.GetWindowState(EVehicleDoor.seat_back_right), EVehicleWindowState.Open) {
      mask = mask | 2;
    }
    return mask;
  }

  private func ProbeStaticOcclusion(origin: Vector4, emitterPos: Vector4) -> Float {
    let target: Vector4 = new Vector4(emitterPos.X, emitterPos.Y, emitterPos.Z + 1.05, 1.0);
    let delta: Vector4 = target - origin;
    let dist: Float = Vector4.Length(delta);
    if dist < 1.2 {
      return 0.0;
    }
    let sq: ref<SpatialQueriesSystem> = GameInstance.GetSpatialQueriesSystem(this.GetGameInstance());
    if !IsDefined(sq) {
      return 0.0;
    }
    let hlen: Float = MaxF(SqrtF(delta.X * delta.X + delta.Y * delta.Y), 0.0001);
    let px: Float = -delta.Y / hlen;
    let py: Float = delta.X / hlen;

    let occ: Float = 0.0;
    let res: TraceResult;
    if sq.SyncRaycastByCollisionGroup(origin, target, n"Static", res, false, false) {
      let hitPos = new Vector4(res.position.X, res.position.Y, res.position.Z, 1.0);
      if Vector4.Distance(origin, hitPos) < dist - 0.25 {
        occ += 0.50;
      }
    }
    let leftEnd = new Vector4(target.X + px * 0.9, target.Y + py * 0.9, target.Z, 1.0);
    if sq.SyncRaycastByCollisionGroup(origin, leftEnd, n"Static", res, false, false) {
      let hitPos = new Vector4(res.position.X, res.position.Y, res.position.Z, 1.0);
      if Vector4.Distance(origin, hitPos) < Vector4.Distance(origin, leftEnd) - 0.25 {
        occ += 0.20;
      }
    }
    let rightEnd = new Vector4(target.X - px * 0.9, target.Y - py * 0.9, target.Z, 1.0);
    if sq.SyncRaycastByCollisionGroup(origin, rightEnd, n"Static", res, false, false) {
      let hitPos = new Vector4(res.position.X, res.position.Y, res.position.Z, 1.0);
      if Vector4.Distance(origin, hitPos) < Vector4.Distance(origin, rightEnd) - 0.25 {
        occ += 0.20;
      }
    }
    let topEnd = new Vector4(target.X, target.Y, target.Z + 0.9, 1.0);
    if sq.SyncRaycastByCollisionGroup(origin, topEnd, n"Static", res, false, false) {
      let hitPos = new Vector4(res.position.X, res.position.Y, res.position.Z, 1.0);
      if Vector4.Distance(origin, hitPos) < Vector4.Distance(origin, topEnd) - 0.25 {
        occ += 0.10;
      }
    }
    return ClampF(occ, 0.0, 1.0);
  }

  public final func OnSpatialTick() -> Void {
    this.m_tickScheduled = false;
    if !this.m_active {
      return;
    }

    let gi: GameInstance = this.GetGameInstance();
    let player: ref<PlayerPuppet> = GetPlayer(gi);
    if !IsDefined(player) {
      this.ScheduleTick();
      return;
    }

    let cam: ref<CameraSystem> = GameInstance.GetCameraSystem(gi);
    let camXform: WorldTransform;
    cam.GetActiveCameraWorldTransform(camXform);
    let listenerPos: Vector4 = WorldPosition.ToVector4(WorldTransform.GetWorldPosition(camXform));
    let camQuat: Quaternion = WorldTransform.GetOrientation(camXform);
    let listenerFwd: Vector4 = Quaternion.GetForward(camQuat);
    let listenerRight: Vector4 = Quaternion.GetRight(camQuat);

    let veh: ref<VehicleObject> = player.GetMountedVehicle();
    let mode: Int32 = 0;
    let emitterPos: Vector4 = listenerPos;
    let emitterFwd: Vector4 = new Vector4(0.0, 0.0, 0.0, 0.0);
    let emitterRight: Vector4 = new Vector4(0.0, 0.0, 0.0, 0.0);
    let doorMask: Int32 = 0;
    let glassMask: Int32 = 0;

    if IsDefined(veh) {
      this.m_lastVehicle = veh;
      this.m_wasMounted = true;
      mode = 2; // VehicleInside
      emitterPos = veh.GetWorldPosition();
      let vq: Quaternion = veh.GetWorldOrientation();
      emitterFwd = Quaternion.GetForward(vq);
      emitterRight = Quaternion.GetRight(vq);
      doorMask = this.DoorOpenMask(veh);
      glassMask = this.WindowMask(veh, emitterPos, emitterFwd, emitterRight);
      this.m_cachedOcclusion = 0.0;
    } else {
      if this.m_wasMounted {
        this.m_wasMounted = false;
        this.m_exitGraceTicks = 75; // ~2.5s grace so Pocket Radio wakeup on exit doesn't kill station
      }
      if this.m_exitGraceTicks > 0 {
        this.m_exitGraceTicks -= 1;
      }

      if this.m_radioportMode {
        mode = 1; // Radioport
        this.m_cachedOcclusion = 0.0;
      } else if IsDefined(this.m_lastVehicle) {
        mode = 3; // VehicleOutside
        emitterPos = this.m_lastVehicle.GetWorldPosition();
        let vq: Quaternion = this.m_lastVehicle.GetWorldOrientation();
        emitterFwd = Quaternion.GetForward(vq);
        emitterRight = Quaternion.GetRight(vq);
        doorMask = this.DoorOpenMask(this.m_lastVehicle);
        glassMask = this.WindowMask(this.m_lastVehicle, emitterPos, emitterFwd, emitterRight);
        this.m_occTickCount += 1;
        if this.m_occTickCount >= 3 {
          this.m_occTickCount = 0;
          this.m_cachedOcclusion = this.ProbeStaticOcclusion(listenerPos, emitterPos);
        }
      }
    }

    let paused: Bool = GameInstance.GetTimeSystem(gi).IsTimeDilationActive(n"pauseMenu");
    let radioVol: Float = 1.0;

    SpatialRadioUpdateSpatial(
      mode,
      listenerPos,
      listenerFwd,
      listenerRight,
      emitterPos,
      emitterFwd,
      emitterRight,
      doorMask,
      glassMask,
      this.m_cachedOcclusion,
      false,
      paused,
      radioVol
    );

    this.ScheduleTick();
  }
}
