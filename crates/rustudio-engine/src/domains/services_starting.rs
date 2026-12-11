//! Starting DataModel tree population for Play / Run sessions.
//!
//! Adapted from `roblox-engine-emulator` (`src/services/starting.rs` and
//! `src/services/stats_items.txt`): ensures the exact Roblox starting services,
//! `GuiService.ScreenshotHud`, `NetworkClient.ClientReplicator`, and the
//! `Stats` `StatsItem` hierarchy exist in deterministic order.

use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::{ustr, InstanceBuilder};
use rustudio_core::doc::Document;

use crate::runtime::Side;

use super::{service_instance_name, CLIENT_STARTING_SERVICES, SERVER_STARTING_SERVICES};

/// Exact `Stats` item tree (adapted from `roblox-engine-emulator`
/// `src/services/stats_items.txt`).
const STATS_ITEMS: &str = r#"[session]
s PerformanceStats
	s Memory
		s CoreMemory
		s PlaceMemory
			s HttpCache
			s Instances
			s Signals
			s LuaHeap
			s Script
			s PhysicsCollision
			s BaseParts
			s GraphicsSolidModels
			s GraphicsHSR
			s GraphicsMeshParts
			s GraphicsParticles
			s GraphicsParts
			s GraphicsSpatialHash
			s GraphicsTerrain
			s GraphicsTexture
			s GraphicsTextureCharacter
			s Sounds
			s TerrainVoxels
			s TerrainPhysics
			s Gui
			s Animation
			s Navigation
			s GeometryCSG
			s GraphicsSlimModels
		s UntrackedMemory
		s PlaceScriptMemory
			s MemoryCategory_*256
		s CoreScriptMemory
			s MemoryCategory_*256
	s MaxMemory
	s CPU
	s MaxCPU
	s GPU
	s MaxGPU
	s Ping
	s MaxPing
	s NetworkReceived
	s MaxNetworkReceived
	s NetworkSent
	s MaxNetworkSent
s RenderBreakdown
	s Undefined
	s Opaque
	s Transparent
	s Terrain
	s Grass
	s UI
	s Decal
	s Cloud
	s GenericPostProcess
	s SSAO
	s DOF
	s Particles
	s Sky
s Workspace
	s FPS
	s Heartbeat
	s Environment Speed %
	s World
		s Primitives
		s Joints
		s Contacts
		s Non-Anchored Assemblies
		s Sleeping Assemblies
		s Sleep Checking Assemblies
		s Awake Assemblies
	s Contacts
		s CtctStageCtcts
		s SteppingCtcts
	s Kernel
		s Constraints
	s File Operations
		s Total Load Time
		s SyncHttpGet Time
		s XML Load Time
		s Join All Time
s Sound
	s CPU
		s Dsp
		s Stream
		s Geometry
		s Update
	s ChannelsPlaying
	s Current
	s Max
	s # Sounds
	s # Unused
s Luau
	s disabled
	s threads
	s AverageGcTime
s Network
	s Packets Thread
		s Rate
		s Activity
		s Physics Senders
		s Send Buffer Health
[connection]
s Network Ping
i Data Ping
s StreamingEnabled
s Compression
s Stats
s Send kBps
	s MtuSize
s Send Buffer Health
s BandwidthExceeded
s CongestionControlExceeded
s Receive kBps
s Packet Queue
s Sent Data Packets
	i Size
	s Throttle
	s Queue Size
	s Time In Queue
	t New Items Per Sec
	t Items Sent Per Sec
s OutPhysicsDetails
	t CFrameOnly
		i Size
	t Mechanism
		i Size
	t Translation
		i Size
	t Rotation
		i Size
	t Velocity
		i Size
s InPhysicsDetails
	t CFrameOnly
		i Size
	t Mechanism
		i Size
	t Translation
		i Size
	t Rotation
		i Size
	t Velocity
		i Size
s DataPingDetails
	s LQToS
	s LBcsQ
	s RakPing
	s RRakRecvToAppPop
	s RAppPopToDeserialize
	s RDeserializeToPBQ
	s RQToS
	s RBscQ
	s LRakRecvToAppPop
	s LAppPopToSerialize
	s LDeserializeToProcess
	s EstTotal
	s MeasuredTotal
	s unrelLQToS
	s unrelLBcsQ
	s unrelRakPing
	s unrelRRakRecvToAppPop
	s unrelRAppPopToDeserialize
	s unrelRDeserializeToPBQ
	s unrelRQToS
	s unrelRBscQ
	s unrelLRakRecvToAppPop
	s unrelLAppPopToSerialize
	s unrelLDeserializeToProcess
	s unrelEstTotal
	s unrelMeasuredTotal
s Send Data Types
	t InstanceNew
		i Size
	t InstanceDelete
		i Size
	t Ping
		i Size
	t Data
		i Size
	t Behavior
		i Size
	t State
		i Size
	t Appearance
		i Size
	t Team
		i Size
	t Video
		i Size
	t Control
		i Size
	t Events
		i Size
	t InstanceDestroy
		i Size
	t PureObjectDelete
		i Size
s Received Data Types
	t InstanceNew
		i Size
	t InstanceDelete
		i Size
	t Ping
		i Size
	t Data
		i Size
	t Behavior
		i Size
	t State
		i Size
	t Appearance
		i Size
	t Team
		i Size
	t Video
		i Size
	t Control
		i Size
	t Events
		i Size
	t InstanceDestroy
		i Size
	t PureObjectDelete
		i Size
s Sent Physics Packets
	i Size
	s Throttle
	s Smoothed
	i Items Per Packet
s SentTouchPackets
	i Size
	i WaitingTouches
s Received Packets
s Received Data Packets
	s Queue Size
	s Instance Size
	s Waiting Refs
	s Size
s Received ISR Packets
	s Size
s Received LR Packets
	s Size
s Received Physics Packets
	s Average Lag
	s Average Buffer Seek
	s Max Buffer Seek
	s Wrong Order
	s Size
s Sent ISR Packets
	s Size
s In ISR Physics Details
	s Mechanism
		s Size
	s CFrameOnly
		s Size
	s Translation
		s Size
	s Rotation
		s Size
	s Velocity
		s Size
s Out ISR Physics Details
	s Mechanism
		s Size
	s CFrameOnly
		s Size
	s Translation
		s Size
	s Rotation
		s Size
	s Velocity
		s Size
s Sent Cluster Packets
	i Size
s Received Cluster Packets
	s Size
s Received Touch Packets
	s Size
s ElapsedTime
s MaxPacketLoss
s TotalInDataBW
s TotalOutDataBW
s TotalRakIn
s TotalRakOut
s OutBufferHealth
[client]
s PropSync
	s ItemCount
	s AckCount
s Received Stream Data
	d AvgReadTimePerItem
	d AvgInstancesPerItem
	i RequestedInstanceAvg
	s PendingRequestCount
	s GCDistance
	s NumRegions
	s CurrentRadius
	s NumReplicationFoci
	s NumPrefetches
	s PlayerPosition
		s X
		s Y
		s Z
	s PlayerRegion
		s X
		s Y
		s Z
	s LastKnownServerStreamCenter
		s X
		s Y
		s Z
s Lr Data
	s LrBytesRecv
	s LrSegmentsRecv
	s LrEstimatedRawRecv
	s LrEstimatedOptimizedRecv
	s LrActualPreCompressRecv
	s LrActualPostCompressRecv
	s LrAssetsRecv
	s LrAssetsByDeltaRecv
	s LrDeltasRecv
	s LrCancelRecv
	s LrRemoveRecv
	s LrCompleteRecv
	s LrInlineRecv
	s LrIgnoreRecv
	s LrHashFail
	s LrHashCheck
	s LrMemCountRecv
	s LrMemEstBytesRecv
[server]
s PropSync
	s ItemCount
	s RejectionCount
s Num Parts Owned
s Send Stream Data
	s Avg Packet Size
	s Avg Instance per step
	s Client instance quota
s Lr Data
	s LrBytesSend
	s LrSegmentsSend
	s LrEstimatedRawSend
	s LrEstimatedOptimizedSend
	s LrActualPreCompressSend
	s LrActualPostCompressSend
	s LrAssetsSend
	s LrAssetsByDeltaSend
	s LrDeltasSend
	s LrCancelSend
	s LrRemoveSend
	s LrCompleteSend
	s LrInlineSend
	s LrIgnoreSend
	s LrHashFail
	s LrHashCheck
	s LrMemCountSend
	s LrMemEstBytesSend
"#;

fn stats_item_class(tag: char) -> &'static str {
    match tag {
        'i' => "RunningAverageItemInt",
        'd' => "RunningAverageItemDouble",
        't' => "TotalCountTimeIntervalItem",
        _ => "StatsItem",
    }
}

fn find_child_by_class(doc: &Document, parent: Ref, class: &str) -> Option<Ref> {
    doc.dom.get_by_ref(parent)?.children().iter().copied().find(|&c| {
        doc.dom.get_by_ref(c).is_some_and(|i| i.class == class)
    })
}

fn find_child_by_name(doc: &Document, parent: Ref, name: &str) -> Option<Ref> {
    doc.dom.get_by_ref(parent)?.children().iter().copied().find(|&c| {
        doc.dom.get_by_ref(c).is_some_and(|i| i.name == name)
    })
}

fn populate_stats_section(doc: &mut Document, parent: Ref, section: &str) {
    let mut in_section = false;
    let mut stack: Vec<Ref> = vec![parent];
    for line in STATS_ITEMS.lines() {
        if line.starts_with('[') {
            in_section = line == section;
            stack.truncate(1);
            continue;
        }
        if !in_section || line.is_empty() {
            continue;
        }
        let depth = line.bytes().take_while(|&b| b == b'\t').count();
        let rest = &line[depth..];
        let mut chars = rest.chars();
        let Some(tag) = chars.next() else { continue };
        let Some(' ') = chars.next() else { continue };
        let name = chars.as_str();
        let class = stats_item_class(tag);
        stack.truncate(depth + 1);
        let Some(&owner) = stack.last() else { continue };
        if let Some(prefix) = name.strip_suffix("*256") {
            let mut last_ref = owner;
            for idx in 0..256u32 {
                let item_name = format!("{prefix}{idx}");
                if let Some(existing) = find_child_by_name(doc, owner, &item_name) {
                    last_ref = existing;
                } else {
                    last_ref = doc.dom.insert(
                        owner,
                        InstanceBuilder::new(class).with_name(item_name),
                    );
                }
            }
            stack.push(last_ref);
        } else {
            let child = if let Some(existing) = find_child_by_name(doc, owner, name) {
                existing
            } else {
                doc.dom.insert(owner, InstanceBuilder::new(class).with_name(name))
            };
            stack.push(child);
        }
    }
}

/// Ensures Roblox's starting services, `GuiService.ScreenshotHud`,
/// `NetworkClient.ClientReplicator`, and the `Stats` `StatsItem` hierarchy
/// exist in deterministic order for a Play / Run session.
pub fn populate_starting_tree(doc: &mut Document, side: Side) {
    let root = doc.dom.root_ref();
    let list = if side == Side::Client {
        CLIENT_STARTING_SERVICES
    } else {
        SERVER_STARTING_SERVICES
    };

    let mut ordered_services = Vec::with_capacity(list.len());
    for &class in list {
        let svc_ref = if let Some(existing) = find_child_by_class(doc, root, class) {
            // Preserve Roblox's canonical service instance name when still default.
            let expected_name = service_instance_name(class);
            if expected_name != class {
                if let Some(inst) = doc.dom.get_by_ref_mut(existing) {
                    if inst.name == class {
                        inst.name = expected_name.to_string();
                    }
                }
            }
            existing
        } else {
            let svc_name = service_instance_name(class);
            let mut b = InstanceBuilder::new(class).with_name(svc_name);
            if class == "JointsService" {
                b = b.with_property("Archivable", Variant::Bool(false));
            }
            let r = doc.dom.insert(root, b);
            doc.mark_tree(r);
            r
        };
        if class == "JointsService" {
            if let Some(inst) = doc.dom.get_by_ref_mut(svc_ref) {
                let k = ustr("Archivable");
                if !inst.properties.contains_key(&k) {
                    inst.properties.insert(k, Variant::Bool(false));
                }
            }
        }
        ordered_services.push(svc_ref);
    }

    // Reorder DataModel children so starting services lead in exact Roblox order.
    let rest: Vec<Ref> = doc
        .dom
        .get_by_ref(root)
        .map(|i| {
            i.children()
                .iter()
                .copied()
                .filter(|c| !ordered_services.contains(c))
                .collect()
        })
        .unwrap_or_default();
    for &r in &ordered_services {
        doc.dom.transfer_within(r, root);
    }
    for r in rest {
        doc.dom.transfer_within(r, root);
    }

    // GuiService.ScreenshotHud
    if let Some(gui_svc) = find_child_by_class(doc, root, "GuiService") {
        if find_child_by_class(doc, gui_svc, "ScreenshotHud").is_none() {
            let hud = doc.dom.insert(
                gui_svc,
                InstanceBuilder::new("ScreenshotHud").with_name("ScreenshotHud"),
            );
            doc.mark_tree(hud);
        }
    }

    // Client NetworkClient.ClientReplicator
    if side == Side::Client {
        if let Some(nc) = find_child_by_class(doc, root, "NetworkClient") {
            if find_child_by_class(doc, nc, "ClientReplicator").is_none() {
                let rep = doc.dom.insert(
                    nc,
                    InstanceBuilder::new("ClientReplicator").with_name("ClientReplicator"),
                );
                doc.mark_tree(rep);
            }
        }
    }

    // Stats hierarchy
    if let Some(stats) = find_child_by_class(doc, root, "Stats") {
        populate_stats_section(doc, stats, "[session]");
        if side == Side::Client {
            if let Some(net) = find_child_by_name(doc, stats, "Network") {
                let holder = if let Some(existing) = find_child_by_name(doc, net, "ServerStatsItem") {
                    existing
                } else {
                    doc.dom.insert(
                        net,
                        InstanceBuilder::new("StatsItem").with_name("ServerStatsItem"),
                    )
                };
                populate_stats_section(doc, holder, "[connection]");
                populate_stats_section(doc, holder, "[client]");
            }
        }
        doc.mark_tree(stats);
    }
}
