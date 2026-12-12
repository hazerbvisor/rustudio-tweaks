-- Bind before playing. Rebinding the same track replaces its previous listeners.
-- local disconnect = Clip.Bind(track, character)
-- track:Play()
-- disconnect() -- when retiring the track

local bindings = {}

-- TimePosition is sampled when the signal runs, which may be after the marker.
-- Recover the authored timestamp for the closest matching occurrence.
local function markerTime(name, parameter, position)
    local time, distance = position, math.huge
    for _, marker in ipairs(Clip.Markers[name] or {}) do
        if marker.parameter == parameter then
            local delta = math.abs(position - marker.seconds)
            if delta < distance then
                time, distance = marker.seconds, delta
            end
        end
    end
    return time
end

function Clip.Unbind(track)
    local disconnect = bindings[track]
    if disconnect then disconnect() end
end

function Clip.Bind(track, rig)
    assert(typeof(track) == "Instance" and track:IsA("AnimationTrack"), "Expected an AnimationTrack")
    assert(typeof(rig) == "Instance" and rig:IsA("Model"), "Expected a rig Model")
    Clip.Unbind(track)
    local connections = {}
    local function disconnect()
        if bindings[track] ~= disconnect then return end
        bindings[track] = nil
        for _, connection in ipairs(connections) do
            connection:Disconnect()
        end
        table.clear(connections)
    end
    bindings[track] = disconnect
    table.insert(connections, track.Destroying:Connect(disconnect))
    table.insert(connections, rig.Destroying:Connect(disconnect))
    for name, fragment in pairs(Clip.Fragments) do
        if not Clip.Markers[name] then continue end
        local signal = track:GetMarkerReachedSignal(name)
        table.insert(connections, signal:Connect(function(parameter)
            if bindings[track] ~= disconnect then return end
            local seconds = markerTime(name, parameter, track.TimePosition)
            local frame = math.round(seconds * Clip.FrameRate)
            fragment(rig, name, parameter, frame, seconds, track.Speed < 0, false, false, track)
        end))
    end
    return disconnect
end

return Clip
