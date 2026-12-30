-- Runs once in each new Luau state, before any script and before its globals become read-only.
--
-- A script that takes too long is stopped between two of its instructions. These library functions can
-- run for minutes within a single one, so they get bounds on what they are given.

local MAX_SUBJECT = 256 * 1024
local MAX_PATTERN = 256
local MAX_MOVE = 1000 * 1000

for _, name in { "find", "match", "gmatch", "gsub", "split" } do
	local original = string[name]
	string[name] = function(subject, pattern, ...)
		if #tostring(subject) > MAX_SUBJECT then
			error(`string.{name} takes text of up to {MAX_SUBJECT} bytes`, 2)
		end
		if pattern ~= nil and #tostring(pattern) > MAX_PATTERN then
			error(`string.{name} takes patterns of up to {MAX_PATTERN} bytes`, 2)
		end
		return original(subject, pattern, ...)
	end
end

local move = table.move
function table.move(from, first, last, ...)
	if type(first) == "number" and type(last) == "number" and last - first > MAX_MOVE then
		error(`table.move moves up to {MAX_MOVE} elements`, 2)
	end
	return move(from, first, last, ...)
end

local sort = table.sort
function table.sort(list, comes_before)
	-- Comparisons by a function can be interrupted.
	return sort(list, comes_before or function(a, b)
		return a < b
	end)
end
