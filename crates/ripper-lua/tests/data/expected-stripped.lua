local list = { items = {}, count = 0, 10, 20, 30, ["two words"] = true }
list.__index = list

local function func(a1, a2, a3)
    if a1 < a2 then
        return a2
    elseif a3 < a1 then
        return a3
    end
    return a1
end

function list.new(a1)
    local result = setmetatable({}, list)
    result.name = a1 or "unknown"
    result.isOpen = a1 ~= nil and #a1 > 0
    return result
end

function list:add(a2, a3, ...)
    local result = select("#", ...)
    if not a2 or a3 <= 0 and result == 0 then
        print("nothing to add", a2)
        return false
    end
    self.items[a2], self.count = func(a3, 1, 100), self.count + 1
    return true, result
end

function list:total()
    local number = 0
    local value
    for k, v in pairs(self.items) do
        number = number + v
        if value == nil or self.items[value] < v then
            value = k
        end
    end
    for i = 1, 10, 2 do
        if i == 7 then
            break
        end
        number = number - i % 3
    end
    while number > 1000 do
        number = number / 2
    end
    repeat
        local value_2 = number < 500
        number = number - 1
    until value_2
    return number, value
end

local list_2 = {
    close = function(a1)
        a1.isOpen = false
        return function()
            a1.isOpen = not a1.isOpen
        end
    end,
}
print(list.new("a \"quoted\"\nname").name .. " " .. list_2.close({}), func(5, 0, 3) ^ 2)
return list
